//! Keys that both kinds of consoles know. The phone sends text on its own.

use whiter_console::{KeyboardLayout, Modifiers, Scancode, TerminalKey};

/// The keyboard that a guest believes to have.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum Keyboard {
    Us,
    TurkishQ,
}

impl From<Keyboard> for KeyboardLayout {
    fn from(keyboard: Keyboard) -> Self {
        match keyboard {
            Keyboard::Us => Self::Us,
            Keyboard::TurkishQ => Self::TurkishQ,
        }
    }
}

/// Keys that are not text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SpecialKey {
    Enter,
    Backspace,
    Tab,
    Escape,
    Up,
    Down,
    Right,
    Left,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    /// The key with the logo of Windows. Terminals do not have it.
    System,
    /// From 1 to 12.
    Function {
        number: u8,
    },
}

/// Keys that are held while another one is pressed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, uniffi::Record)]
pub struct HeldKeys {
    pub control: bool,
    pub alt: bool,
    pub shift: bool,
    /// The key with the logo of Windows.
    pub system: bool,
}

const CONTROL: Scancode = Scancode::new(0x1d);
const ALT: Scancode = Scancode::new(0x38);
const SHIFT: Scancode = Scancode::new(0x2a);
const SYSTEM: Scancode = Scancode::extended(0x5b);

impl HeldKeys {
    pub(crate) fn modifiers(self) -> Modifiers {
        Modifiers {
            shift: self.shift,
            alt: self.alt,
            control: self.control,
        }
    }

    pub(crate) fn scancodes(self) -> impl Iterator<Item = Scancode> {
        let held = [
            (self.control, CONTROL),
            (self.alt, ALT),
            (self.shift, SHIFT),
            (self.system, SYSTEM),
        ];
        held.into_iter()
            .filter_map(|(is_held, code)| is_held.then_some(code))
    }
}

impl SpecialKey {
    pub(crate) fn terminal_key(self) -> Option<TerminalKey> {
        Some(match self {
            Self::Enter => TerminalKey::Enter,
            Self::Backspace => TerminalKey::Backspace,
            Self::Tab => TerminalKey::Tab,
            Self::Escape => TerminalKey::Escape,
            Self::Up => TerminalKey::Up,
            Self::Down => TerminalKey::Down,
            Self::Right => TerminalKey::Right,
            Self::Left => TerminalKey::Left,
            Self::Home => TerminalKey::Home,
            Self::End => TerminalKey::End,
            Self::PageUp => TerminalKey::PageUp,
            Self::PageDown => TerminalKey::PageDown,
            Self::Insert => TerminalKey::Insert,
            Self::Delete => TerminalKey::Delete,
            Self::Function { number } => TerminalKey::Function(number),
            Self::System => return None,
        })
    }

    pub(crate) fn scancode(self) -> Option<Scancode> {
        Some(match self {
            Self::Enter => Scancode::new(0x1c),
            Self::Backspace => Scancode::new(0x0e),
            Self::Tab => Scancode::new(0x0f),
            Self::Escape => Scancode::new(0x01),
            Self::Up => Scancode::extended(0x48),
            Self::Down => Scancode::extended(0x50),
            Self::Right => Scancode::extended(0x4d),
            Self::Left => Scancode::extended(0x4b),
            Self::Home => Scancode::extended(0x47),
            Self::End => Scancode::extended(0x4f),
            Self::PageUp => Scancode::extended(0x49),
            Self::PageDown => Scancode::extended(0x51),
            Self::Insert => Scancode::extended(0x52),
            Self::Delete => Scancode::extended(0x53),
            Self::System => SYSTEM,
            Self::Function { number } => match number {
                1..=10 => Scancode::new(0x3a + number),
                11 | 12 => Scancode::new(0x4c + number),
                _ => return None,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn function_keys_are_where_they_belong() {
        let code = |number| SpecialKey::Function { number }.scancode();
        assert_eq!(code(1), Some(Scancode::new(0x3b)));
        assert_eq!(code(10), Some(Scancode::new(0x44)));
        assert_eq!(code(11), Some(Scancode::new(0x57)));
        assert_eq!(code(12), Some(Scancode::new(0x58)));
        assert_eq!(code(13), None);
    }
}
