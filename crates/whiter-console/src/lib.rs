//! Screens and terminals of workloads for all native clients. Nothing here knows how a picture
//! gets on a window.

#![forbid(unsafe_code)]

mod clipboard;
mod layout;
mod rdp;
mod rfb;
mod screen;
mod sound;
mod terminal;

use thiserror::Error;

pub use crate::layout::KeyboardLayout;
pub use crate::rdp::{RdpTarget, open_rdp};
pub use crate::rfb::open_rfb;
pub use crate::screen::{
    Area, Buttons, Picture, Scancode, Screen, ScreenInput, ScreenPhase, ScreenSession, ScreenState,
};
pub use crate::sound::{Sample, Sound};
pub use crate::terminal::{Modifiers, Terminal, TerminalKey};
pub use vt100::{Cell, Color};

#[derive(Debug, Error)]
pub enum ConsoleError {
    #[error("the connection has failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("the other side does not follow the protocol: {0}")]
    Protocol(String),
    #[error("{0}")]
    Refused(String),
    /// Someone has to decide whether it is the right one, and then name it in [`RdpTarget`].
    #[error("the certificate of {host} is not known yet: {fingerprint}")]
    UnknownCertificate { host: String, fingerprint: String },
    #[error("the certificate of {0} is not the one that was trusted")]
    ChangedCertificate(String),
}
