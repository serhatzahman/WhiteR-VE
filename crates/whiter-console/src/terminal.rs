//! What a shell writes, as cells on a screen, and keys as a shell expects them.

use std::num::NonZeroU16;

use vt100::{Callbacks, Parser, Screen};

const SCROLLBACK: usize = 5000;

/// Keys that are not text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalKey {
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
    /// From 1 to 12.
    Function(u8),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub alt: bool,
    pub control: bool,
}

impl Modifiers {
    fn is_empty(self) -> bool {
        self == Self::default()
    }

    /// As xterm counts them.
    fn parameter(self) -> u8 {
        1 + u8::from(self.shift) + 2 * u8::from(self.alt) + 4 * u8::from(self.control)
    }
}

/// Programs ask terminals who they are and where the cursor is, and some wait for the answer.
#[derive(Default)]
struct Answers {
    pending: Vec<u8>,
    title: Option<String>,
}

impl Callbacks for Answers {
    fn set_window_title(&mut self, _: &mut Screen, title: &[u8]) {
        let title = String::from_utf8_lossy(title);
        self.title = Some(
            title
                .chars()
                .filter(|c| !c.is_control())
                .take(120)
                .collect(),
        );
    }

    fn unhandled_csi(
        &mut self,
        screen: &mut Screen,
        first: Option<u8>,
        second: Option<u8>,
        params: &[&[u16]],
        command: char,
    ) {
        let parameter = params.first().and_then(|values| values.first()).copied();
        match (first, second, command, parameter.unwrap_or_default()) {
            (None, None, 'n', 5) => self.pending.extend(b"\x1b[0n"),
            (None, None, 'n', 6) => {
                let (row, col) = screen.cursor_position();
                let answer = format!("\x1b[{};{}R", row + 1, col + 1);
                self.pending.extend(answer.as_bytes());
            }
            // A VT220 with colors.
            (None, None, 'c', 0) => self.pending.extend(b"\x1b[?62;22c"),
            (Some(b'>'), None, 'c', 0) => self.pending.extend(b"\x1b[>1;10;0c"),
            _ => {}
        }
    }
}

pub struct Terminal {
    parser: Parser<Answers>,
}

impl Terminal {
    pub fn new(cols: u16, rows: u16) -> Self {
        let (rows, cols) = size(cols, rows);
        Self {
            parser: Parser::new_with_callbacks(rows, cols, SCROLLBACK, Answers::default()),
        }
    }

    /// Returns what has to be sent back.
    pub fn feed(&mut self, output: &[u8]) -> Vec<u8> {
        self.parser.process(output);
        std::mem::take(&mut self.parser.callbacks_mut().pending)
    }

    pub fn resize(&mut self, cols: u16, rows: u16) {
        let (rows, cols) = size(cols, rows);
        self.parser.set_size(rows, cols);
    }

    /// The size, the cells, and the cursor.
    pub fn screen(&self) -> &Screen {
        self.parser.screen()
    }

    pub fn title(&self) -> Option<&str> {
        self.parser.callbacks().title.as_deref()
    }

    /// Goes back to earlier output, or forward again.
    pub fn scroll(&mut self, lines: i32) {
        let screen = self.parser.screen_mut();
        let distance = usize::try_from(lines.unsigned_abs()).unwrap_or(usize::MAX);
        let current = screen.scrollback();
        screen.set_scrollback(if lines > 0 {
            current.saturating_add(distance)
        } else {
            current.saturating_sub(distance)
        });
    }

    pub fn scroll_to_end(&mut self) {
        self.parser.screen_mut().set_scrollback(0);
    }

    /// Text that someone has typed.
    pub fn encode_text(&self, text: &str, modifiers: Modifiers) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(text.len() + 1);
        for c in text.chars() {
            if modifiers.alt {
                bytes.push(0x1b);
            }
            let control = modifiers.control.then(|| control_code(c)).flatten();
            match control {
                Some(code) => bytes.push(code),
                None => bytes.extend(c.encode_utf8(&mut [0; 4]).as_bytes()),
            }
        }
        bytes
    }

    pub fn encode_key(&self, key: TerminalKey, modifiers: Modifiers) -> Vec<u8> {
        let letter = |letter: char| {
            if !modifiers.is_empty() {
                format!("\x1b[1;{}{letter}", modifiers.parameter())
            } else if self.screen().application_cursor() {
                format!("\x1bO{letter}")
            } else {
                format!("\x1b[{letter}")
            }
        };
        let number = |number: u8| {
            if modifiers.is_empty() {
                format!("\x1b[{number}~")
            } else {
                format!("\x1b[{number};{}~", modifiers.parameter())
            }
        };
        let alt = if modifiers.alt { "\x1b" } else { "" };
        let text = match key {
            TerminalKey::Enter => format!("{alt}\r"),
            TerminalKey::Backspace if modifiers.control => format!("{alt}\x08"),
            TerminalKey::Backspace => format!("{alt}\x7f"),
            TerminalKey::Tab if modifiers.shift => "\x1b[Z".to_owned(),
            TerminalKey::Tab => "\t".to_owned(),
            TerminalKey::Escape => "\x1b".to_owned(),
            TerminalKey::Up => letter('A'),
            TerminalKey::Down => letter('B'),
            TerminalKey::Right => letter('C'),
            TerminalKey::Left => letter('D'),
            TerminalKey::Home => letter('H'),
            TerminalKey::End => letter('F'),
            TerminalKey::Insert => number(2),
            TerminalKey::Delete => number(3),
            TerminalKey::PageUp => number(5),
            TerminalKey::PageDown => number(6),
            TerminalKey::Function(n @ 1..=4) if modifiers.is_empty() => {
                format!("\x1bO{}", char::from(b'O' + n))
            }
            TerminalKey::Function(n @ 1..=4) => letter(char::from(b'O' + n)),
            TerminalKey::Function(n) => match n {
                5 => number(15),
                6..=10 => number(n + 11),
                11 | 12 => number(n + 12),
                _ => String::new(),
            },
        };
        text.into_bytes()
    }

    /// Programs that ask for it are told that nobody has typed this, so that a shell does not run
    /// the lines at once.
    pub fn encode_paste(&self, text: &str) -> Vec<u8> {
        // Nothing in the text can end the paste early.
        let clean: String = text
            .replace("\r\n", "\r")
            .chars()
            .map(|c| if c == '\n' { '\r' } else { c })
            .filter(|c| !c.is_control() || matches!(c, '\r' | '\t'))
            .collect();
        if self.screen().bracketed_paste() {
            format!("\x1b[200~{clean}\x1b[201~").into_bytes()
        } else {
            clean.into_bytes()
        }
    }
}

fn size(cols: u16, rows: u16) -> (NonZeroU16, NonZeroU16) {
    let at_least = |size, least: NonZeroU16| NonZeroU16::new(size).unwrap_or(least).max(least);
    (
        at_least(rows, NonZeroU16::MIN),
        at_least(cols, NonZeroU16::MIN.saturating_add(1)),
    )
}

fn control_code(c: char) -> Option<u8> {
    let c = u8::try_from(c).ok()?.to_ascii_uppercase();
    match c {
        b'@'..=b'_' => Some(c & 0x1f),
        b' ' | b'2' => Some(0),
        b'3'..=b'7' => Some(c - b'3' + 0x1b),
        b'8' | b'?' => Some(0x7f),
        b'/' => Some(0x1f),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers {
        shift: false,
        alt: false,
        control: false,
    };

    #[test]
    fn output_becomes_cells_and_questions_get_an_answer() {
        let mut terminal = Terminal::new(20, 3);
        let answer = terminal.feed(b"\x1b]2;box\x07\x1b[31mred\x1b[0m\r\nok\x1b[6n\x1b[c");
        assert_eq!(answer, b"\x1b[2;3R\x1b[?62;22c");
        assert_eq!(terminal.title(), Some("box"));
        let cell = terminal.screen().cell(0, 1);
        assert_eq!(cell.map(|cell| cell.contents()), Some("e"));
        assert_eq!(cell.map(vt100::Cell::fgcolor), Some(vt100::Color::Idx(1)));

        terminal.feed(b"\r\n3\r\n4\r\n5");
        assert!(!terminal.screen().contents().contains("red"));
        terminal.scroll(10);
        assert!(terminal.screen().contents().contains("red"));
        terminal.scroll_to_end();
        assert!(terminal.screen().contents().contains('5'));
        terminal.resize(0, 0);
    }

    #[test]
    fn keys_are_encoded_like_in_xterm() {
        let mut terminal = Terminal::new(80, 24);
        let control = Modifiers {
            control: true,
            ..NONE
        };
        for (key, modifiers, expected) in [
            (TerminalKey::Up, NONE, "\x1b[A"),
            (TerminalKey::Left, control, "\x1b[1;5D"),
            (TerminalKey::Delete, NONE, "\x1b[3~"),
            (TerminalKey::Function(1), NONE, "\x1bOP"),
            (TerminalKey::Function(5), NONE, "\x1b[15~"),
            (TerminalKey::Function(6), NONE, "\x1b[17~"),
            (TerminalKey::Function(12), control, "\x1b[24;5~"),
        ] {
            let encoded = terminal.encode_key(key, modifiers);
            assert_eq!(String::from_utf8_lossy(&encoded), expected, "{key:?}");
        }
        terminal.feed(b"\x1b[?1h");
        assert_eq!(terminal.encode_key(TerminalKey::Up, NONE), b"\x1bOA");
        assert_eq!(terminal.encode_text("c", control), [3]);
        assert_eq!(terminal.encode_text("\u{131}", NONE), "\u{131}".as_bytes());
    }

    #[test]
    fn a_paste_cannot_pretend_to_be_typed() {
        let mut terminal = Terminal::new(80, 24);
        assert_eq!(terminal.encode_paste("a\r\nb"), b"a\rb");
        terminal.feed(b"\x1b[?2004h");
        assert_eq!(
            terminal.encode_paste("a\n\x1b[201~rm"),
            b"\x1b[200~a\r[201~rm\x1b[201~"
        );
    }
}
