//! Screens of VMs, and desktops of guests.

use std::sync::Arc;

use whiter_client::Guarded;
use whiter_console::{
    Buttons, KeyboardLayout, RdpTarget, ScreenInput, ScreenPhase, ScreenSession, open_rdp, open_rfb,
};

use crate::actions::{ActionWatcher, CONSENT};
use crate::keys::{HeldKeys, Keyboard, SpecialKey};
use crate::{BridgeError, Cluster};

/// Samples per second of [`ScreenConsole::take_sound`].
const SOUND_RATE: u32 = 48_000;

/// A guest that offers its desktop, without the cluster in between.
#[derive(Clone, uniffi::Record)]
pub struct RemoteDesktop {
    /// Address or name of the guest, which can be a name in a tailnet.
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub domain: Option<String>,
    pub width: u16,
    pub height: u16,
    /// SHA-256 fingerprint that someone has accepted.
    pub certificate: Option<String>,
}

/// Part of the picture that is different now.
#[derive(uniffi::Record)]
pub struct Frame {
    pub screen_width: u32,
    pub screen_height: u32,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    /// RGBA, row by row, without gaps.
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone, uniffi::Enum)]
pub enum ScreenStatus {
    Connecting,
    /// `revision` changes whenever something was drawn.
    Live {
        revision: u64,
    },
    /// With the reason, unless it is the usual end.
    Ended {
        reason: Option<String>,
    },
}

/// Connected as long as it exists.
#[derive(uniffi::Object)]
pub struct ScreenConsole(ScreenSession);

#[uniffi::export(async_runtime = "tokio")]
impl ScreenConsole {
    /// Waits until something else was drawn than at `revision`.
    pub async fn wait(&self, revision: u64) -> ScreenStatus {
        let mut state = self.0.screen.watch();
        loop {
            let now = state.borrow_and_update().clone();
            match now.phase {
                ScreenPhase::Live if now.revision != revision => {
                    return ScreenStatus::Live {
                        revision: now.revision,
                    };
                }
                ScreenPhase::Ended(reason) => return ScreenStatus::Ended { reason },
                _ => {}
            }
            if state.changed().await.is_err() {
                return ScreenStatus::Ended { reason: None };
            }
        }
    }

    /// What was drawn since the last call, or the whole picture.
    pub fn take_picture(&self, whole: bool) -> Option<Frame> {
        self.0.screen.with_picture(|picture| {
            let changed = picture.take_changes();
            let (screen_width, screen_height) = (picture.width(), picture.height());
            let (x, y, width, height) = match changed {
                _ if whole => (0, 0, screen_width, screen_height),
                Some(area) => (area.x, area.y, area.width, area.height),
                None => return None,
            };
            let mut pixels = Vec::with_capacity(width * height * 4);
            for row in y..y + height {
                let start = (row * screen_width + x) * 4;
                pixels.extend(picture.pixels().get(start..start + width * 4)?);
            }
            let small = |size: usize| u32::try_from(size).ok();
            (width > 0 && height > 0).then_some(())?;
            Some(Frame {
                screen_width: small(screen_width)?,
                screen_height: small(screen_height)?,
                x: small(x)?,
                y: small(y)?,
                width: small(width)?,
                height: small(height)?,
                pixels,
            })
        })
    }

    pub fn point(&self, x: u16, y: u16, left: bool, middle: bool, right: bool) {
        let buttons = Buttons {
            left,
            middle,
            right,
        };
        self.0.send(ScreenInput::Pointer { x, y, buttons });
    }

    /// In steps of a mouse wheel, up and right are positive.
    pub fn wheel(&self, horizontal: i8, vertical: i8) {
        self.0.send(ScreenInput::Wheel {
            horizontal,
            vertical,
        });
    }

    pub fn press(&self, key: SpecialKey, held: HeldKeys) {
        let keys: Vec<_> = held.scancodes().chain(key.scancode()).collect();
        self.0.press(&keys);
    }

    /// Presses the keys that write the text on the keyboard of the guest. Returns the characters
    /// that this keyboard does not have.
    pub fn type_text(&self, text: String, keyboard: Keyboard, held: HeldKeys) -> String {
        let layout = KeyboardLayout::from(keyboard);
        let mut missing = String::new();
        for c in text.chars() {
            match layout.keys(c) {
                Some(keys) => {
                    let keys: Vec<_> = held.scancodes().chain(keys).collect();
                    self.0.press(&keys);
                }
                None => missing.push(c),
            }
        }
        missing
    }

    /// Whether the guest sends its sound, which it does not in the beginning.
    pub fn listen(&self, is_on: bool) {
        self.0.send(ScreenInput::Sound(is_on));
    }

    /// The next 20 ms of sound with [`SOUND_RATE`]: 16 bits for the left, then for the right, with
    /// the low byte first. Empty if there is nothing to hear.
    pub fn take_sound(&self) -> Vec<u8> {
        let mut samples = [[0; 2]; SOUND_RATE as usize / 50];
        if !self.0.screen.sound.play(SOUND_RATE, &mut samples) {
            return Vec::new();
        }
        let bytes = samples.iter().flatten().flat_map(|half| half.to_le_bytes());
        bytes.collect()
    }

    /// Waits until something else than `known` was copied in the guest. `None` once it has ended.
    pub async fn copied(&self, known: Option<String>) -> Option<String> {
        let mut state = self.0.screen.watch();
        loop {
            let now = state.borrow_and_update().clone();
            match now.clipboard {
                Some(text) if known.as_deref() != Some(&*text) => return Some(text.to_string()),
                _ if matches!(now.phase, ScreenPhase::Ended(_)) => return None,
                _ => state.changed().await.ok()?,
            }
        }
    }

    /// Gives the text to the clipboard of the guest, which needs an agent for that.
    pub fn copy(&self, text: String) {
        self.0.send(ScreenInput::Clipboard(text));
    }

    /// Asks the guest for another size. Not every guest can follow.
    pub fn resize(&self, width: u16, height: u16) {
        self.0.send(ScreenInput::Resize { width, height });
    }
}

#[uniffi::export(async_runtime = "tokio")]
impl Cluster {
    /// The screen of a VM with its keyboard and mouse. It may need an approval.
    pub async fn open_screen(
        &self,
        vmid: u32,
        watcher: Arc<dyn ActionWatcher>,
    ) -> Result<Arc<ScreenConsole>, BridgeError> {
        let workload = self.client().workload(vmid).await?;
        let guarded = Guarded::display(&workload);
        let ask = |_: &_| watcher.awaits_approval();
        let permission = self.client().call_guarded(&guarded, CONSENT, ask).await?;
        let console = self.client().open_display(&permission).await?;
        Ok(Arc::new(ScreenConsole(open_rfb(console.into_stream()))))
    }

    /// Fails with [`BridgeError::UnknownCertificate`] if nobody has accepted one. The tunnel of
    /// the cluster is used if it leads to the guest.
    pub async fn open_desktop(
        &self,
        desktop: RemoteDesktop,
    ) -> Result<Arc<ScreenConsole>, BridgeError> {
        let target = RdpTarget {
            host: desktop.host,
            port: desktop.port,
            username: desktop.username,
            password: desktop.password.into(),
            domain: desktop.domain,
            width: desktop.width,
            height: desktop.height,
            certificate: desktop.certificate,
            tunnel: self.client().tunnel().cloned(),
        };
        Ok(Arc::new(ScreenConsole(open_rdp(target).await?)))
    }
}
