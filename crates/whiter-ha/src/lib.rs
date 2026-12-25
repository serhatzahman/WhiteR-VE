//! What a cluster decides on its own: where workloads run, when they move, in which order groups
//! start, and what happens at which time.
//!
//! Everything here only computes. The API carries the decisions out.

#![forbid(unsafe_code)]

pub mod calendar;
pub mod energy;
pub mod placement;
pub mod settings;

pub use calendar::{Calendar, CalendarAction, ScheduledAction};
pub use energy::{EnergyDay, EnergyPrice};
pub use placement::{Guest, Host, HostPool, Load, Move, MoveReason, Placement, Stuck};
pub use settings::{
    Bmc, BmcProtocol, DrsMode, DrsSettings, Maintenance, NodeSettings, PlacementRule, Priority,
    RuleKind, Standby, VApp, VAppMember, WakeOnLan, WorkloadPolicy,
};
