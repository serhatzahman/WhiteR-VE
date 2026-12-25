//! Which keys someone would press on a keyboard to write a text. On-screen keyboards deliver
//! characters, but guests only know positions of keys.

use crate::Scancode;

/// The keyboard that the guest believes to have.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum KeyboardLayout {
    #[default]
    Us,
    TurkishQ,
}

const SHIFT: Scancode = Scancode::new(0x2a);
const ALT_GR: Scancode = Scancode::extended(0x38);

/// First key, and what a row of keys writes without and with shift.
type Row = (u8, &'static str, &'static str);

const US: &[Row] = &[
    (0x02, "1234567890-=", "!@#$%^&*()_+"),
    (0x10, "qwertyuiop[]", "QWERTYUIOP{}"),
    (0x1e, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
    (0x2b, "\\zxcvbnm,./", "|ZXCVBNM<>?"),
];
const TURKISH_Q: &[Row] = &[
    (0x02, "1234567890*-", "!'^+%&/()=?_"),
    (0x10, "qwertyuıopğü", "QWERTYUIOPĞÜ"),
    (0x1e, "asdfghjklşi\"", "ASDFGHJKLŞİé"),
    (0x2b, ",zxcvbnmöç.", ";ZXCVBNMÖÇ:"),
    (0x56, "<", ">"),
];
const TURKISH_ALT_GR: &[(char, u8)] = &[
    ('£', 0x03),
    ('#', 0x04),
    ('$', 0x05),
    ('½', 0x06),
    ('{', 0x08),
    ('[', 0x09),
    (']', 0x0a),
    ('}', 0x0b),
    ('\\', 0x0c),
    ('|', 0x0d),
    ('@', 0x10),
    ('€', 0x12),
    ('~', 0x1b),
    ('`', 0x2b),
];

impl KeyboardLayout {
    /// The keys to press together, modifiers first. `None` if no key writes the character.
    pub fn keys(self, c: char) -> Option<Vec<Scancode>> {
        match c {
            '\n' | '\r' => return Some(vec![Scancode::new(0x1c)]),
            '\t' => return Some(vec![Scancode::new(0x0f)]),
            ' ' => return Some(vec![Scancode::new(0x39)]),
            _ => {}
        }
        let rows = match self {
            Self::Us => US,
            Self::TurkishQ => TURKISH_Q,
        };
        for (first, plain, shifted) in rows {
            let key = |keys: &str| {
                let index = keys.chars().position(|known| known == c)?;
                Some(Scancode::new(first + u8::try_from(index).ok()?))
            };
            if let Some(key) = key(plain) {
                return Some(vec![key]);
            }
            if let Some(key) = key(shifted) {
                return Some(vec![SHIFT, key]);
            }
        }
        if self == Self::TurkishQ {
            let found = TURKISH_ALT_GR.iter().find(|(known, _)| *known == c);
            return found.map(|(_, code)| vec![ALT_GR, Scancode::new(*code)]);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_character_of_a_layout_has_its_own_keys() {
        let ascii = || (' '..='~').chain("\n\t".chars());
        for (layout, more) in [
            (KeyboardLayout::Us, ""),
            (KeyboardLayout::TurkishQ, "ğüşıöçĞÜŞİÖÇ€£"),
        ] {
            let mut seen = std::collections::HashMap::new();
            for c in ascii().chain(more.chars()) {
                let keys = layout.keys(c);
                assert!(keys.is_some(), "{layout:?} has no '{c}'");
                let other = seen.insert(keys, c);
                assert!(other.is_none(), "{layout:?}: '{c}' and {other:?}");
            }
        }
        assert_eq!(KeyboardLayout::Us.keys('ğ'), None);
    }

    #[test]
    fn keys_are_where_they_belong() {
        let shifted = |code| Some(vec![SHIFT, Scancode::new(code)]);
        assert_eq!(KeyboardLayout::Us.keys('A'), shifted(0x1e));
        assert_eq!(KeyboardLayout::Us.keys('?'), shifted(0x35));
        assert_eq!(KeyboardLayout::Us.keys('~'), shifted(0x29));
        assert_eq!(
            KeyboardLayout::Us.keys('\\'),
            Some(vec![Scancode::new(0x2b)])
        );
        assert_eq!(
            KeyboardLayout::TurkishQ.keys('i'),
            Some(vec![Scancode::new(0x28)])
        );
        assert_eq!(
            KeyboardLayout::TurkishQ.keys('@'),
            Some(vec![ALT_GR, Scancode::new(0x10)])
        );
        assert_eq!(KeyboardLayout::TurkishQ.keys('/'), shifted(0x08));
    }
}
