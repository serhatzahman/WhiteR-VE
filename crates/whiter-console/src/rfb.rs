//! Client of the remote framebuffer protocol (RFC 6143), which QEMU offers as the screen of a VM.
//! The connection comes from the API of the host, which has already checked who is there.

use std::sync::Arc;

use flate2::{Decompress, FlushDecompress, Status};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::ConsoleError;
use crate::clipboard::{self, Message};
use crate::screen::{
    Area, Buttons, Inputs, PIXEL, Picture, Screen, ScreenInput, ScreenPhase, ScreenSession,
};
use crate::sound::stereo;

const TILE: usize = 64;
const MAX_TEXT: usize = 1024 * 1024;
const MAX_SOUND: usize = 1024 * 1024;
/// Samples per second. QEMU does not offer more.
const SOUND_RATE: u32 = 48_000;

mod encoding {
    pub const RAW: i32 = 0;
    pub const COPY: i32 = 1;
    pub const ZRLE: i32 = 16;
    pub const SIZE: i32 = -223;
    pub const LAYOUT: i32 = -308;
    /// Extension of QEMU for keys without a layout.
    pub const SCANCODES: i32 = -258;
    /// Extension of QEMU for what the guest plays.
    pub const SOUND: i32 = -259;
    pub const CLIPBOARD: i32 = 0xc0a1_e5ce_u32.cast_signed();
}

/// Shows the screen at the other end of `stream`.
pub fn open_rfb<S>(stream: S) -> ScreenSession
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    ScreenSession::start(|screen, inputs| run(stream, screen, inputs))
}

/// What the reading half tells the writing one.
enum Notice {
    /// The last picture has arrived completely.
    Drawn,
    Size(u16, u16),
    /// The server understands scancodes.
    Scancodes,
    /// The server can send sound.
    Sound,
    Clipboard(Message),
    /// The server can change the size, and calls its only monitor so.
    Resizable(u32),
}

async fn run<S>(stream: S, screen: Arc<Screen>, inputs: Inputs) -> Result<(), ConsoleError>
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::with_capacity(256 * 1024, reader);
    let (width, height) = greet(&mut reader, &mut writer).await?;
    screen.with_picture(|picture| picture.resize(width.into(), height.into()))?;

    let (notices, noticed) = mpsc::unbounded_channel();
    let mut decoder = Decoder::new();
    let read = async {
        loop {
            read_message(&mut reader, &screen, &mut decoder, &notices).await?;
        }
    };
    let write = send_all(&mut writer, (width, height), inputs, noticed);
    let result = tokio::select! {
        result = read => result,
        result = write => result,
    };
    match result {
        // Nothing can follow any more, which is how a machine that is switched off looks like.
        Err(ConsoleError::Io(err))
            if err.kind() == std::io::ErrorKind::UnexpectedEof
                && screen.state().phase == ScreenPhase::Live =>
        {
            Ok(())
        }
        other => other,
    }
}

/// Returns the size of the screen.
async fn greet<R, W>(reader: &mut R, writer: &mut W) -> Result<(u16, u16), ConsoleError>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let version: [u8; 12] = read_array(reader).await?;
    if !version.starts_with(b"RFB 003.00") || version[10] < b'7' {
        return Err(ConsoleError::Protocol("not a known screen".to_owned()));
    }
    writer.write_all(b"RFB 003.008\n").await?;
    let count = reader.read_u8().await?;
    if count == 0 {
        return Err(ConsoleError::Refused(read_text(reader).await?));
    }
    let mut methods = vec![0; count.into()];
    reader.read_exact(&mut methods).await?;
    if !methods.contains(&1) {
        return Err(ConsoleError::Refused(
            "the screen wants a password".to_owned(),
        ));
    }
    writer.write_all(&[1]).await?;
    if reader.read_u32().await? != 0 {
        return Err(ConsoleError::Refused(read_text(reader).await?));
    }
    // Others may look at the same time.
    writer.write_all(&[1]).await?;
    let size = (reader.read_u16().await?, reader.read_u16().await?);
    let _format: [u8; 16] = read_array(reader).await?;
    read_text(reader).await?;

    // Pixels as in `Picture`: red first, and nothing in the fourth byte.
    let mut setup = vec![
        0, 0, 0, 0, 32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 0, 8, 16, 0, 0, 0,
    ];
    let encodings = [
        encoding::ZRLE,
        encoding::COPY,
        encoding::RAW,
        encoding::SIZE,
        encoding::LAYOUT,
        encoding::SCANCODES,
        encoding::SOUND,
        encoding::CLIPBOARD,
    ];
    setup.extend([2, 0, 0, 8]);
    setup.extend(encodings.iter().flat_map(|encoding| encoding.to_be_bytes()));
    writer.write_all(&setup).await?;
    writer.flush().await?;
    Ok(size)
}

async fn read_array<const N: usize>(
    reader: &mut (impl AsyncRead + Unpin),
) -> Result<[u8; N], ConsoleError> {
    let mut bytes = [0; N];
    reader.read_exact(&mut bytes).await?;
    Ok(bytes)
}

async fn read_text(reader: &mut (impl AsyncRead + Unpin)) -> Result<String, ConsoleError> {
    let length = usize::try_from(reader.read_u32().await?).unwrap_or(usize::MAX);
    let bytes = read_block(reader, length, MAX_TEXT).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

async fn read_block(
    reader: &mut (impl AsyncRead + Unpin),
    length: usize,
    limit: usize,
) -> Result<Vec<u8>, ConsoleError> {
    if length > limit {
        return Err(ConsoleError::Protocol(format!("{length} bytes at once")));
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).await?;
    Ok(bytes)
}

fn request_picture(incremental: bool, (width, height): (u16, u16)) -> Vec<u8> {
    let mut message = vec![3, u8::from(incremental), 0, 0, 0, 0];
    message.extend(width.to_be_bytes());
    message.extend(height.to_be_bytes());
    message
}

async fn send_all<W: AsyncWrite + Unpin>(
    writer: &mut W,
    mut size: (u16, u16),
    mut inputs: Inputs,
    mut noticed: mpsc::UnboundedReceiver<Notice>,
) -> Result<(), ConsoleError> {
    writer.write_all(&request_picture(false, size)).await?;
    writer.flush().await?;
    let mut pointer = Pointer::default();
    let mut monitor = None;
    let mut wanted = None;
    let mut knows_scancodes = false;
    let mut sound = Listening::default();
    let mut shared = Clipboard::default();
    loop {
        let mut message = Vec::new();
        tokio::select! {
            notice = noticed.recv() => match notice {
                Some(Notice::Drawn) => message.extend(request_picture(true, size)),
                Some(Notice::Size(width, height)) => {
                    size = (width, height);
                    message.extend(request_picture(false, size));
                }
                Some(Notice::Scancodes) => knows_scancodes = true,
                Some(Notice::Sound) => {
                    sound.is_possible = true;
                    message.extend(sound.change());
                }
                Some(Notice::Clipboard(notice)) => message.extend(shared.answer(&notice)?),
                Some(Notice::Resizable(id)) => {
                    // It is not known before the first picture, but windows are.
                    let is_first = monitor.replace(id).is_none();
                    if let Some(wanted) = wanted.filter(|_| is_first) {
                        message.extend(set_size(id, wanted));
                    }
                }
                None => return Ok(()),
            },
            next = inputs.next() => {
                let Some(next) = next else { return Ok(()) };
                for input in next {
                    match input {
                        ScreenInput::Key { scancode, pressed } if knows_scancodes => {
                            let high = if scancode.extended { 0x80 } else { 0 };
                            message.extend([255, 0, 0, u8::from(pressed), 0, 0, 0, 0, 0, 0, 0]);
                            message.push(scancode.code | high);
                        }
                        ScreenInput::Key { .. } => {}
                        ScreenInput::Resize { width, height } => {
                            wanted = Some((width, height));
                            if let Some(id) = monitor {
                                message.extend(set_size(id, (width, height)));
                            }
                        }
                        ScreenInput::Clipboard(text) => message.extend(shared.offer(text)),
                        ScreenInput::Sound(wanted) => {
                            sound.is_wanted = wanted;
                            message.extend(sound.change());
                        }
                        ScreenInput::Pointer { x, y, buttons } => {
                            pointer = Pointer { x, y, buttons };
                            message.extend(pointer.message(0));
                        }
                        ScreenInput::Wheel { horizontal, vertical } => {
                            message.extend(pointer.turn(vertical, 0x08, 0x10));
                            message.extend(pointer.turn(horizontal, 0x40, 0x20));
                        }
                    }
                }
            }
        }
        writer.write_all(&message).await?;
        writer.flush().await?;
    }
}

/// Whether the server sends what the guest plays.
#[derive(Default)]
struct Listening {
    is_possible: bool,
    is_wanted: bool,
    is_on: bool,
}

impl Listening {
    fn change(&mut self) -> Vec<u8> {
        let is_on = self.is_possible && self.is_wanted;
        if std::mem::replace(&mut self.is_on, is_on) == is_on {
            return Vec::new();
        }
        if !is_on {
            return vec![255, 1, 0, 1];
        }
        // 16 bits with a sign for two loudspeakers.
        let mut message = vec![255, 1, 0, 2, 3, 2];
        message.extend(SOUND_RATE.to_be_bytes());
        message.extend([255, 1, 0, 0]);
        message
    }
}

/// What was copied here, until the guest wants it.
#[derive(Default)]
struct Clipboard {
    text: Option<String>,
    is_extended: bool,
}

impl Clipboard {
    fn offer(&mut self, text: String) -> Vec<u8> {
        if text.is_empty() || text.len() > clipboard::MOST_BYTES {
            return Vec::new();
        }
        let message = if self.is_extended {
            clipboard::notify(true)
        } else {
            clipboard::plain(&text)
        };
        self.text = Some(text);
        message
    }

    fn answer(&mut self, message: &Message) -> Result<Vec<u8>, ConsoleError> {
        Ok(match message {
            Message::Capabilities => {
                self.is_extended = true;
                clipboard::capabilities()
            }
            Message::Available => clipboard::request(),
            Message::Peek => clipboard::notify(self.text.is_some()),
            Message::Wanted => match &self.text {
                Some(text) => clipboard::provide(text)?,
                None => Vec::new(),
            },
            Message::Text(_) | Message::Other => Vec::new(),
        })
    }
}

fn set_size(monitor: u32, (width, height): (u16, u16)) -> Vec<u8> {
    let mut message = vec![251, 0];
    message.extend(width.to_be_bytes());
    message.extend(height.to_be_bytes());
    message.extend([1, 0]);
    message.extend(monitor.to_be_bytes());
    message.extend([0; 4]);
    message.extend(width.to_be_bytes());
    message.extend(height.to_be_bytes());
    message.extend([0; 4]);
    message
}

#[derive(Default)]
struct Pointer {
    x: u16,
    y: u16,
    buttons: Buttons,
}

impl Pointer {
    /// `wheel` is another button for this moment.
    fn message(&self, wheel: u8) -> [u8; 6] {
        let Buttons {
            left,
            middle,
            right,
        } = self.buttons;
        let mask = u8::from(left) | (u8::from(middle) << 1) | (u8::from(right) << 2) | wheel;
        let [x, y] = [self.x, self.y].map(u16::to_be_bytes);
        [5, mask, x[0], x[1], y[0], y[1]]
    }

    fn turn(&self, steps: i8, forward: u8, back: u8) -> Vec<u8> {
        let wheel = if steps > 0 { forward } else { back };
        let click = [self.message(wheel), self.message(0)].concat();
        click.repeat(steps.unsigned_abs().into())
    }
}

async fn read_message(
    reader: &mut (impl AsyncRead + Unpin),
    screen: &Screen,
    decoder: &mut Decoder,
    notices: &mpsc::UnboundedSender<Notice>,
) -> Result<(), ConsoleError> {
    match reader.read_u8().await? {
        0 => {
            reader.read_u8().await?;
            for _ in 0..reader.read_u16().await? {
                read_part(reader, screen, decoder, notices).await?;
            }
            screen.show();
            let _ = notices.send(Notice::Drawn);
        }
        // Colours, which only pictures with a palette have.
        1 => {
            let _head: [u8; 3] = read_array(reader).await?;
            let count = usize::from(reader.read_u16().await?);
            read_block(reader, count * 6, usize::MAX).await?;
        }
        // Bell.
        2 => {}
        // Clipboard.
        3 => {
            let _head: [u8; 3] = read_array(reader).await?;
            let length = reader.read_i32().await?;
            let size = usize::try_from(length.unsigned_abs()).unwrap_or(usize::MAX);
            if size > MAX_TEXT {
                // Nobody wants to paste that, but the screen can go on.
                let mut rest = reader.take(u64::try_from(size).unwrap_or(u64::MAX));
                tokio::io::copy(&mut rest, &mut tokio::io::sink()).await?;
                return Ok(());
            }
            let content = read_block(reader, size, MAX_TEXT).await?;
            if length >= 0 {
                let letters: String = content.iter().copied().map(char::from).collect();
                screen.copy_text(&clipboard::readable(letters.as_bytes()));
            } else {
                match Message::read(&content)? {
                    Message::Text(text) => screen.copy_text(&text),
                    message => {
                        let _ = notices.send(Notice::Clipboard(message));
                    }
                }
            }
        }
        255 => {
            let kind = reader.read_u8().await?;
            match (kind, reader.read_u16().await?) {
                (1, 0) => screen.sound.flush(),
                (1, 1) => {}
                (1, 2) => {
                    let length = usize::try_from(reader.read_u32().await?).unwrap_or(usize::MAX);
                    let content = read_block(reader, length, MAX_SOUND).await?;
                    screen.sound.add(SOUND_RATE, stereo(&content));
                }
                _ => return Err(ConsoleError::Protocol("unknown extension".to_owned())),
            }
        }
        other => {
            return Err(ConsoleError::Protocol(format!("unknown message {other}")));
        }
    }
    Ok(())
}

async fn read_part(
    reader: &mut (impl AsyncRead + Unpin),
    screen: &Screen,
    decoder: &mut Decoder,
    notices: &mpsc::UnboundedSender<Notice>,
) -> Result<(), ConsoleError> {
    let mut head = [0u16; 4];
    for value in &mut head {
        *value = reader.read_u16().await?;
    }
    let [x, y, width, height] = head;
    let area = Area {
        x: x.into(),
        y: y.into(),
        width: width.into(),
        height: height.into(),
    };
    let pixels = area.width * area.height;
    match reader.read_i32().await? {
        encoding::RAW => {
            screen.with_picture(|picture| picture.check(area))?;
            let content = read_block(reader, pixels * PIXEL, usize::MAX).await?;
            screen.with_picture(|picture| picture.draw(area, &content, area.width * PIXEL))?;
        }
        encoding::COPY => {
            let from = Area {
                x: reader.read_u16().await?.into(),
                y: reader.read_u16().await?.into(),
                ..area
            };
            screen.with_picture(|picture| picture.copy(from, area.x, area.y))?;
        }
        encoding::ZRLE => {
            screen.with_picture(|picture| picture.check(area))?;
            let length = usize::try_from(reader.read_u32().await?).unwrap_or(usize::MAX);
            let content = read_block(reader, length, Decoder::limit(area)).await?;
            let tiles = decoder.inflate(&content, Decoder::limit(area))?;
            screen.with_picture(|picture| draw_tiles(picture, area, tiles))?;
        }
        encoding::SIZE => {
            screen.with_picture(|picture| picture.resize(area.width, area.height))?;
            let _ = notices.send(Notice::Size(width, height));
        }
        encoding::LAYOUT => {
            let count = usize::from(reader.read_u8().await?);
            let _padding: [u8; 3] = read_array(reader).await?;
            let monitors = read_block(reader, count * 16, usize::MAX).await?;
            let id = monitors
                .first_chunk()
                .map_or(0, |id| u32::from_be_bytes(*id));
            let _ = notices.send(Notice::Resizable(id));
            // The vertical position says whether a request was refused, which changes nothing.
            let known = screen.with_picture(|picture| (picture.width(), picture.height()));
            if y == 0 && known != (area.width, area.height) {
                screen.with_picture(|picture| picture.resize(area.width, area.height))?;
                let _ = notices.send(Notice::Size(width, height));
            }
        }
        encoding::SCANCODES => {
            let _ = notices.send(Notice::Scancodes);
        }
        encoding::SOUND => {
            let _ = notices.send(Notice::Sound);
        }
        other => {
            return Err(ConsoleError::Protocol(format!("unknown encoding {other}")));
        }
    }
    Ok(())
}

/// All parts of a connection continue the same compressed stream.
struct Decoder {
    stream: Decompress,
    tiles: Vec<u8>,
}

impl Decoder {
    fn new() -> Self {
        Self {
            stream: Decompress::new(true),
            tiles: Vec::new(),
        }
    }

    /// Most bytes that the tiles of an area can have.
    fn limit(area: Area) -> usize {
        let tiles = area.width.div_ceil(TILE) * area.height.div_ceil(TILE);
        area.width * area.height * PIXEL + tiles * (1 + 127 * 3) + 1024
    }

    fn inflate(&mut self, content: &[u8], limit: usize) -> Result<&[u8], ConsoleError> {
        let corrupt = || ConsoleError::Protocol("the picture is corrupt".to_owned());
        self.tiles.clear();
        self.tiles.reserve(limit);
        let begin = self.stream.total_in();
        loop {
            let used = usize::try_from(self.stream.total_in() - begin).map_err(|_| corrupt())?;
            let rest = content.get(used..).ok_or_else(corrupt)?;
            let before = (used, self.tiles.len());
            let status = self
                .stream
                .decompress_vec(rest, &mut self.tiles, FlushDecompress::Sync)
                .map_err(|_| corrupt())?;
            let used = usize::try_from(self.stream.total_in() - begin).map_err(|_| corrupt())?;
            let is_stuck = before == (used, self.tiles.len());
            if used == content.len() && (is_stuck || self.tiles.len() < self.tiles.capacity()) {
                return Ok(&self.tiles);
            }
            if is_stuck || matches!(status, Status::StreamEnd) {
                return Err(corrupt());
            }
        }
    }
}

struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], ConsoleError> {
        let (taken, rest) = self
            .0
            .split_at_checked(count)
            .ok_or_else(|| ConsoleError::Protocol("the picture is incomplete".to_owned()))?;
        self.0 = rest;
        Ok(taken)
    }

    fn byte(&mut self) -> Result<u8, ConsoleError> {
        Ok(self.take(1)?.first().copied().unwrap_or_default())
    }

    fn color(&mut self) -> Result<[u8; PIXEL], ConsoleError> {
        let color = self.take(3)?.first_chunk().copied().unwrap_or([0; 3]);
        Ok([color[0], color[1], color[2], 0])
    }

    /// How often a color is repeated.
    fn run(&mut self) -> Result<usize, ConsoleError> {
        let mut length = 1;
        loop {
            let part = self.byte()?;
            length += usize::from(part);
            if part != u8::MAX {
                return Ok(length);
            }
        }
    }
}

fn draw_tiles(picture: &mut Picture, area: Area, content: &[u8]) -> Result<(), ConsoleError> {
    let mut bytes = Bytes(content);
    let mut tile = Vec::with_capacity(TILE * TILE * PIXEL);
    for y in (0..area.height).step_by(TILE) {
        for x in (0..area.width).step_by(TILE) {
            let part = Area {
                x: area.x + x,
                y: area.y + y,
                width: TILE.min(area.width - x),
                height: TILE.min(area.height - y),
            };
            read_tile(&mut bytes, part, &mut tile)?;
            picture.draw(part, &tile, part.width * PIXEL)?;
        }
    }
    Ok(())
}

fn read_tile(bytes: &mut Bytes<'_>, area: Area, tile: &mut Vec<u8>) -> Result<(), ConsoleError> {
    let corrupt = || ConsoleError::Protocol("a tile of the picture is corrupt".to_owned());
    let size = area.width * area.height * PIXEL;
    tile.clear();
    let kind = bytes.byte()?;
    let count = usize::from(kind & 0x7f);
    let mut palette = Vec::with_capacity(count);
    // A run of one color has none, and stands for a palette with the length of one otherwise.
    for _ in 0..count {
        palette.push(bytes.color()?);
    }
    let color = |index: u8| palette.get(usize::from(index)).copied().ok_or_else(corrupt);
    match kind {
        0 => {
            while tile.len() < size {
                tile.extend(bytes.color()?);
            }
        }
        1 => tile.extend(color(0)?.repeat(area.width * area.height)),
        2..=16 => {
            let bits = match count {
                2 => 1,
                3 | 4 => 2,
                _ => 4,
            };
            for _ in 0..area.height {
                let row = bytes.take((area.width * bits).div_ceil(8))?;
                for x in 0..area.width {
                    let byte = row.get(x * bits / 8).copied().unwrap_or_default();
                    let shift = 8 - bits - (x * bits) % 8;
                    tile.extend(color((byte >> shift) & ((1 << bits) - 1))?);
                }
            }
        }
        128 => {
            while tile.len() < size {
                let color = bytes.color()?;
                tile.extend(color.repeat(bytes.run()?.min(area.width * area.height)));
            }
        }
        130.. => {
            while tile.len() < size {
                let index = bytes.byte()?;
                let run = if index & 0x80 == 0 { 1 } else { bytes.run()? };
                let run = run.min(area.width * area.height);
                tile.extend(color(index & 0x7f)?.repeat(run));
            }
        }
        _ => return Err(corrupt()),
    }
    if tile.len() == size {
        Ok(())
    } else {
        Err(corrupt())
    }
}
