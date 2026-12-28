//! Clipboard of a screen in the form that QEMU calls extended: one side says that there is a
//! text, and the other one asks for it when it needs it.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;

use crate::ConsoleError;

/// QEMU ends the connection if there is more.
pub(crate) const MOST_BYTES: usize = 1_000_000;

const TEXT: u32 = 1;
const CAPABILITIES: u32 = 1 << 24;
const REQUEST: u32 = 1 << 25;
const PEEK: u32 = 1 << 26;
const NOTIFY: u32 = 1 << 27;
const PROVIDE: u32 = 1 << 28;

/// What the other side says.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Message {
    /// It understands this form.
    Capabilities,
    /// It has a new text.
    Available,
    /// It wants to know whether there is a text here.
    Peek,
    /// It wants the text.
    Wanted,
    Text(String),
    /// About pictures and the like.
    Other,
}

impl Message {
    pub(crate) fn read(content: &[u8]) -> Result<Self, ConsoleError> {
        let corrupt = || ConsoleError::Protocol("the clipboard is corrupt".to_owned());
        let (flags, rest) = content.split_first_chunk().ok_or_else(corrupt)?;
        let flags = u32::from_be_bytes(*flags);
        let is_text = flags & TEXT != 0;
        Ok(match flags & !0xffff {
            // Together with everything else that the other side can do.
            all if all & CAPABILITIES != 0 => Self::Capabilities,
            NOTIFY if is_text => Self::Available,
            REQUEST if is_text => Self::Wanted,
            PEEK => Self::Peek,
            PROVIDE if is_text => {
                let mut length = [0; 4];
                let mut content = ZlibDecoder::new(rest);
                content.read_exact(&mut length).map_err(|_| corrupt())?;
                let length = u64::from(u32::from_be_bytes(length)).min(MOST_BYTES as u64);
                let mut text = Vec::new();
                let read = content.take(length).read_to_end(&mut text);
                read.map_err(|_| corrupt())?;
                Self::Text(readable(&text))
            }
            _ => Self::Other,
        })
    }
}

/// Windows ends lines in its own way, and some programs end texts with a zero.
pub(crate) fn readable(text: &[u8]) -> String {
    let text = String::from_utf8_lossy(text);
    text.trim_end_matches('\0').replace("\r\n", "\n")
}

fn message(flags: u32, content: &[u8]) -> Vec<u8> {
    // The sign says that it is the extended form.
    let length = i32::try_from(content.len() + 4).unwrap_or(i32::MAX);
    let mut message = vec![6, 0, 0, 0];
    message.extend((-length).to_be_bytes());
    message.extend(flags.to_be_bytes());
    message.extend(content);
    message
}

pub(crate) fn capabilities() -> Vec<u8> {
    let all = CAPABILITIES | REQUEST | PEEK | NOTIFY | PROVIDE | TEXT;
    // Texts are never wanted before they were asked for.
    message(all, &[0; 4])
}

pub(crate) fn request() -> Vec<u8> {
    message(REQUEST | TEXT, &[])
}

pub(crate) fn notify(has_text: bool) -> Vec<u8> {
    message(NOTIFY | if has_text { TEXT } else { 0 }, &[])
}

pub(crate) fn provide(text: &str) -> Result<Vec<u8>, ConsoleError> {
    let length = u32::try_from(text.len()).unwrap_or(u32::MAX);
    let mut content = ZlibEncoder::new(Vec::new(), Compression::fast());
    content.write_all(&length.to_be_bytes())?;
    content.write_all(text.as_bytes())?;
    Ok(message(PROVIDE | TEXT, &content.finish()?))
}

/// For servers without the extended form, which only know the letters of Western Europe.
pub(crate) fn plain(text: &str) -> Vec<u8> {
    let letters = text.chars().map(|c| u8::try_from(c).unwrap_or(b'?'));
    let letters: Vec<u8> = letters.collect();
    let mut message = vec![6, 0, 0, 0];
    message.extend(u32::try_from(letters.len()).unwrap_or(0).to_be_bytes());
    message.extend(letters);
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content(message: &[u8]) -> &[u8] {
        let (length, content) = message.split_at(8);
        let length = length
            .last_chunk()
            .map(|length| i32::from_be_bytes(*length));
        assert_eq!(
            length.map(|length| -length),
            i32::try_from(content.len()).ok()
        );
        content
    }

    #[test]
    fn texts_arrive_as_they_were_sent() -> Result<(), ConsoleError> {
        let sent = provide("çay, kahve\n")?;
        let text = Message::Text("çay, kahve\n".to_owned());
        assert_eq!(Message::read(content(&sent))?, text);
        assert_eq!(Message::read(content(&request()))?, Message::Wanted);
        assert_eq!(Message::read(content(&notify(true)))?, Message::Available);
        assert_eq!(Message::read(content(&notify(false)))?, Message::Other);
        let known = Message::read(content(&capabilities()))?;
        assert_eq!(known, Message::Capabilities);
        Ok(())
    }

    #[test]
    fn nonsense_is_refused() {
        assert!(Message::read(&[1, 2]).is_err());
        let mut broken = (PROVIDE | TEXT).to_be_bytes().to_vec();
        broken.extend([1, 2, 3]);
        assert!(Message::read(&broken).is_err());
    }

    #[test]
    fn other_systems_write_texts_differently() {
        assert_eq!(readable(b"a\r\nb\0"), "a\nb");
        assert_eq!(plain("é€"), [6, 0, 0, 0, 0, 0, 0, 2, 0xe9, b'?']);
    }
}
