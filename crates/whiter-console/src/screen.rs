//! A picture that one side draws and the other one shows, together with what goes back.

use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::ConsoleError;
use crate::sound::Sound;

/// More would not fit on any monitor, but in the memory of nobody.
const MAX_PIXELS: usize = 64 * 1024 * 1024;
pub(crate) const PIXEL: usize = 4;

/// Part of a picture in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Area {
    fn union(self, other: Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Self {
            x,
            y,
            width: right - x,
            height: bottom - y,
        }
    }
}

/// RGBA, row by row, always opaque.
#[derive(Debug, Default)]
pub struct Picture {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
    changed: Option<Area>,
}

impl Picture {
    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// What was drawn since the last call.
    pub fn take_changes(&mut self) -> Option<Area> {
        self.changed.take()
    }

    /// Everything is black afterwards.
    pub(crate) fn resize(&mut self, width: usize, height: usize) -> Result<(), ConsoleError> {
        let count = width
            .checked_mul(height)
            .filter(|count| (1..=MAX_PIXELS).contains(count));
        let count = count
            .ok_or_else(|| ConsoleError::Protocol(format!("impossible size {width}x{height}")))?;
        self.width = width;
        self.height = height;
        self.pixels = [0, 0, 0, u8::MAX].repeat(count);
        self.changed = Some(Area {
            x: 0,
            y: 0,
            width,
            height,
        });
        Ok(())
    }

    pub(crate) fn check(&self, area: Area) -> Result<(), ConsoleError> {
        let fits = area.x + area.width <= self.width && area.y + area.height <= self.height;
        if fits {
            Ok(())
        } else {
            Err(ConsoleError::Protocol(
                "it draws outside of the screen".to_owned(),
            ))
        }
    }

    /// `source` has rows of `stride` bytes, the first of which belongs to the corner of `area`.
    /// The fourth byte of its pixels is ignored.
    pub(crate) fn draw(
        &mut self,
        area: Area,
        source: &[u8],
        stride: usize,
    ) -> Result<(), ConsoleError> {
        self.check(area)?;
        if area.width == 0 || area.height == 0 {
            return Ok(());
        }
        let row = area.width * PIXEL;
        for (line, from) in source.chunks(stride.max(1)).take(area.height).enumerate() {
            let start = ((area.y + line) * self.width + area.x) * PIXEL;
            let to = self.pixels.get_mut(start..start + row).unwrap_or_default();
            for (to, from) in to
                .as_chunks_mut::<PIXEL>()
                .0
                .iter_mut()
                .zip(from.as_chunks::<PIXEL>().0)
            {
                *to = [from[0], from[1], from[2], u8::MAX];
            }
        }
        self.mark(area);
        Ok(())
    }

    /// Moves a part of the picture, which may overlap with where it goes.
    pub(crate) fn copy(&mut self, from: Area, x: usize, y: usize) -> Result<(), ConsoleError> {
        let to = Area { x, y, ..from };
        self.check(from)?;
        self.check(to)?;
        let row = from.width * PIXEL;
        let mut copy_line = |line: usize| {
            let source = ((from.y + line) * self.width + from.x) * PIXEL;
            let target = ((to.y + line) * self.width + to.x) * PIXEL;
            self.pixels.copy_within(source..source + row, target);
        };
        if to.y > from.y {
            (0..from.height).rev().for_each(&mut copy_line);
        } else {
            (0..from.height).for_each(&mut copy_line);
        }
        if from.width > 0 && from.height > 0 {
            self.mark(to);
        }
        Ok(())
    }

    fn mark(&mut self, area: Area) {
        self.changed = Some(self.changed.map_or(area, |known| known.union(area)));
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ScreenPhase {
    #[default]
    Connecting,
    Live,
    /// With the reason, unless it is the usual end.
    Ended(Option<String>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScreenState {
    /// Changes whenever something was drawn.
    pub revision: u64,
    pub phase: ScreenPhase,
    /// What was copied in the guest last, if it shares its clipboard.
    pub clipboard: Option<Arc<str>>,
}

/// Shared between the connection and whoever shows it.
#[derive(Debug, Default)]
pub struct Screen {
    picture: Mutex<Picture>,
    pub sound: Sound,
    state: watch::Sender<ScreenState>,
}

impl Screen {
    /// Nothing can be drawn in the meantime.
    pub fn with_picture<T>(&self, read: impl FnOnce(&mut Picture) -> T) -> T {
        read(&mut self.picture.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub fn state(&self) -> ScreenState {
        self.state.borrow().clone()
    }

    pub fn watch(&self) -> watch::Receiver<ScreenState> {
        self.state.subscribe()
    }

    /// Tells the other side that drawing is complete for now.
    pub(crate) fn show(&self) {
        self.state.send_modify(|state| {
            state.revision += 1;
            state.phase = ScreenPhase::Live;
        });
    }

    pub(crate) fn copy_text(&self, text: &str) {
        self.state
            .send_modify(|state| state.clipboard = Some(text.into()));
    }

    fn end(&self, reason: Option<String>) {
        self.state
            .send_modify(|state| state.phase = ScreenPhase::Ended(reason));
    }
}

/// Pressed buttons of a mouse.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Buttons {
    pub left: bool,
    pub middle: bool,
    pub right: bool,
}

/// Position of a key, as in the first set of codes of PC keyboards. The layout is up to the
/// guest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Scancode {
    pub code: u8,
    /// Whether the keyboard sends `E0` first.
    pub extended: bool,
}

impl Scancode {
    pub const fn new(code: u8) -> Self {
        Self {
            code,
            extended: false,
        }
    }

    pub const fn extended(code: u8) -> Self {
        Self {
            code,
            extended: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScreenInput {
    Pointer {
        x: u16,
        y: u16,
        buttons: Buttons,
    },
    /// In steps of a mouse wheel, up and right are positive.
    Wheel {
        horizontal: i8,
        vertical: i8,
    },
    Key {
        scancode: Scancode,
        pressed: bool,
    },
    /// The window has another size now. Not every guest can follow.
    Resize {
        width: u16,
        height: u16,
    },
    /// This was copied here. Only guests with an agent for it can paste it.
    Clipboard(String),
    /// Whether [`Screen::sound`] is played, which is not so in the beginning.
    Sound(bool),
}

impl ScreenInput {
    fn is_outdated_by(&self, next: &Self) -> bool {
        match (self, next) {
            (
                Self::Pointer {
                    buttons: before, ..
                },
                Self::Pointer { buttons, .. },
            ) => before == buttons,
            (Self::Resize { .. }, Self::Resize { .. })
            | (Self::Clipboard(_), Self::Clipboard(_)) => true,
            _ => false,
        }
    }
}

/// Ends the connection when it is dropped.
#[derive(Debug)]
pub struct ScreenSession {
    pub screen: Arc<Screen>,
    input: mpsc::UnboundedSender<ScreenInput>,
    connection: JoinHandle<()>,
}

impl ScreenSession {
    pub(crate) fn start<F, C>(connect: C) -> Self
    where
        C: FnOnce(Arc<Screen>, Inputs) -> F,
        F: Future<Output = Result<(), ConsoleError>> + Send + 'static,
    {
        let screen = Arc::new(Screen::default());
        let (input, inputs) = mpsc::unbounded_channel();
        let connection = connect(Arc::clone(&screen), Inputs(inputs));
        let shown = Arc::clone(&screen);
        let connection = tokio::spawn(async move {
            shown.end(connection.await.err().map(|err| err.to_string()));
        });
        Self {
            screen,
            input,
            connection,
        }
    }

    /// Has no effect once the connection has ended.
    pub fn send(&self, input: ScreenInput) {
        let _ = self.input.send(input);
    }

    /// Presses the keys one after the other and releases them again.
    pub fn press(&self, keys: &[Scancode]) {
        let press = keys.iter().map(|key| (key, true));
        for (key, pressed) in press.chain(keys.iter().rev().map(|key| (key, false))) {
            self.send(ScreenInput::Key {
                scancode: *key,
                pressed,
            });
        }
    }
}

impl Drop for ScreenSession {
    fn drop(&mut self) {
        self.connection.abort();
    }
}

pub(crate) struct Inputs(mpsc::UnboundedReceiver<ScreenInput>);

impl Inputs {
    /// Everything that has happened in the meantime. Of several movements only the last one
    /// matters. `None` if nobody will send anything any more.
    pub(crate) async fn next(&mut self) -> Option<Vec<ScreenInput>> {
        let mut all = vec![self.0.recv().await?];
        while let Ok(input) = self.0.try_recv() {
            match all.last_mut() {
                Some(last) if last.is_outdated_by(&input) => *last = input,
                _ => all.push(input),
            }
        }
        Some(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_accept_only_what_fits_and_know_what_has_changed() -> Result<(), ConsoleError> {
        let mut picture = Picture::default();
        assert!(picture.resize(0, 10).is_err());
        assert!(picture.resize(usize::MAX, 2).is_err());
        picture.resize(4, 3)?;
        picture.take_changes();
        let area = Area {
            x: 1,
            y: 1,
            width: 2,
            height: 1,
        };
        picture.draw(area, &[9, 8, 7, 0, 6, 5, 4, 0], 8)?;
        assert_eq!(picture.take_changes(), Some(area));
        assert_eq!(
            picture.pixels().get(20..28),
            Some([9, 8, 7, 255, 6, 5, 4, 255].as_slice())
        );
        assert!(picture.draw(Area { x: 3, ..area }, &[0; 8], 8).is_err());

        picture.copy(area, 0, 2)?;
        assert_eq!(
            picture.pixels().get(32..36),
            Some([9, 8, 7, 255].as_slice())
        );
        assert!(picture.copy(area, 0, 3).is_err());
        Ok(())
    }

    #[test]
    fn overlapping_copies_do_not_smear() -> Result<(), ConsoleError> {
        let mut picture = Picture::default();
        picture.resize(1, 4)?;
        let column = |y, height| Area {
            x: 0,
            y,
            width: 1,
            height,
        };
        let rows: Vec<u8> = (1..=4u8).flat_map(|n| [n, n, n, 0]).collect();
        picture.draw(column(0, 4), &rows, 4)?;
        picture.copy(column(0, 3), 0, 1)?;
        let first = |picture: &Picture| -> Vec<u8> {
            picture.pixels().iter().step_by(PIXEL).copied().collect()
        };
        assert_eq!(first(&picture), [1, 1, 2, 3]);
        picture.copy(column(1, 3), 0, 0)?;
        assert_eq!(first(&picture), [1, 2, 3, 3]);
        Ok(())
    }
}
