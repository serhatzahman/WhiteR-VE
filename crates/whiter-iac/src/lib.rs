//! Describes a cluster in text files and makes it match them: the engine behind `whiterctl
//! apply` and behind the provider for Terraform and OpenTofu.
//!
//! What a description leaves out is left as it is. Nothing is deleted because it is missing in
//! one, and nothing that destroys data happens without being allowed explicitly.

#![forbid(unsafe_code)]

mod document;
mod engine;
mod settings;
mod workload;

pub mod provider;

use thiserror::Error;
use whiter_client::ClientError;

pub use crate::document::{Document, WorkloadEntry};
pub use crate::engine::{Context, Plan, Step, StepAction, apply};
pub use crate::settings::{SettingKind, SettingRef};
pub use crate::workload::{
    Change, ContainerNicSpec, ContainerSpec, DeviceSpec, StackSpec, VmSpec, WorkloadSpec,
};

#[derive(Debug, Error)]
pub enum IacError {
    #[error("{0}")]
    Description(String),
    #[error("{what}: {source}")]
    Step { what: String, source: ClientError },
    #[error(transparent)]
    Client(#[from] ClientError),
    /// Something that destroys data has not been allowed.
    #[error("{0}")]
    NotAllowed(String),
    #[error("provider: {0}")]
    Provider(String),
}
