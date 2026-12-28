//! Client for the Network Block Device protocol, which QEMU and `qemu-nbd` serve disks with.
//!
//! Only what is needed to read or fill a disk from its first to its last byte: one request at a
//! time over an established connection.

use std::ops::Range;

use async_trait::async_trait;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use whiter_core::{BlockAccess, BoxedStream, CoreError, CoreResult};

const GREETING: &[u8; 8] = b"NBDMAGIC";
const OPTION_MAGIC: &[u8; 8] = b"IHAVEOPT";
const OPTION_REPLY_MAGIC: u64 = 0x0003_e889_0455_65a9;
const REQUEST_MAGIC: u32 = 0x2560_9513;
const REPLY_MAGIC: u32 = 0x6744_6698;

/// Fixed newstyle negotiation without padding.
const CLIENT_FLAGS: u32 = 0b11;
const OPTION_GO: u32 = 7;
const OPTION_STRUCTURED_REPLY: u32 = 8;
const OPTION_SET_META_CONTEXT: u32 = 10;
const REPLY_ACK: u32 = 1;
const REPLY_INFO: u32 = 3;
const REPLY_CONTEXT: u32 = 4;
/// From here on.
const REPLY_ERROR: u32 = 1 << 31;
const INFO_EXPORT: u16 = 0;
const MAX_REPLY_BYTES: u32 = 64 * 1024;

const FLAG_READ_ONLY: u16 = 1 << 1;
const FLAG_WRITE_ZEROES: u16 = 1 << 6;

const READ: u16 = 0;
const WRITE: u16 = 1;
const DISCONNECT: u16 = 2;
const FLUSH: u16 = 3;
const WRITE_ZEROES: u16 = 6;
const BLOCK_STATUS: u16 = 7;

const CHUNK_MAGIC: u32 = 0x668e_33ef;
const CHUNK_IS_LAST: u16 = 1;
const CHUNK_NONE: u16 = 0;
const CHUNK_BLOCK_STATUS: u16 = 5;
const STATUS_DIRTY: u32 = 1;
/// How much of a disk one question about its state covers.
const STATUS_BYTES: u64 = 1 << 30;
const MAX_STATUS_REPLY_BYTES: u32 = 16 * 1024 * 1024;

/// Largest request every server accepts.
const MAX_REQUEST_BYTES: usize = 32 * 1024 * 1024;

fn protocol_error(reason: &str) -> CoreError {
    CoreError::Storage(format!("a disk server answered unexpectedly: {reason}"))
}

fn connection_error(err: std::io::Error) -> CoreError {
    CoreError::Storage(format!("the connection to a disk server failed: {err}"))
}

pub struct NbdClient {
    stream: BoxedStream,
    size: u64,
    flags: u16,
    next_handle: u64,
}

impl NbdClient {
    /// Opens the disk called `export`.
    pub async fn connect(mut stream: BoxedStream, export: &str) -> CoreResult<Self> {
        greet(&mut stream).await?;
        let (size, flags) = go(&mut stream, export).await?;
        Ok(Self {
            stream,
            size,
            flags,
            next_handle: 1,
        })
    }

    async fn request(
        &mut self,
        kind: u16,
        offset: u64,
        length: usize,
        data: &[u8],
    ) -> CoreResult<()> {
        let end = offset.checked_add(length as u64);
        if length > MAX_REQUEST_BYTES || end.is_none_or(|end| end > self.size) {
            return Err(CoreError::Validation(
                "the request goes beyond the end of the disk".to_owned(),
            ));
        }
        let handle = self.next_handle;
        self.next_handle += 1;
        // Below the limit checked above.
        let header = request_header(kind, handle, offset, length as u32);
        let stream = &mut self.stream;
        stream.write_all(&header).await.map_err(connection_error)?;
        stream.write_all(data).await.map_err(connection_error)?;
        stream.flush().await.map_err(connection_error)?;
        if kind == DISCONNECT {
            return Ok(());
        }
        let magic = stream.read_u32().await.map_err(connection_error)?;
        let error = stream.read_u32().await.map_err(connection_error)?;
        let answered = stream.read_u64().await.map_err(connection_error)?;
        if magic != REPLY_MAGIC || answered != handle {
            return Err(protocol_error("the answer belongs to something else"));
        }
        if error != 0 {
            return Err(CoreError::Storage(format!(
                "a disk server reports error {error} at offset {offset}"
            )));
        }
        Ok(())
    }

    fn ensure_writable(&self) -> CoreResult<()> {
        if self.flags & FLAG_READ_ONLY == 0 {
            return Ok(());
        }
        Err(CoreError::Conflict("the disk is read-only".to_owned()))
    }
}

async fn greet(stream: &mut BoxedStream) -> CoreResult<()> {
    let mut magic = [0; 16];
    stream
        .read_exact(&mut magic)
        .await
        .map_err(connection_error)?;
    if magic[..8] != GREETING[..] || magic[8..] != OPTION_MAGIC[..] {
        return Err(protocol_error("it does not speak the protocol"));
    }
    let server_flags = stream.read_u16().await.map_err(connection_error)?;
    if u32::from(server_flags) & CLIENT_FLAGS != CLIENT_FLAGS {
        return Err(protocol_error("its version is too old"));
    }
    let flags = CLIENT_FLAGS.to_be_bytes();
    stream.write_all(&flags).await.map_err(connection_error)
}

/// Asks for an option and returns the types and contents of the answers before the last one.
async fn negotiate(
    stream: &mut BoxedStream,
    option: u32,
    content: &[u8],
) -> CoreResult<Vec<(u32, Vec<u8>)>> {
    let length =
        u32::try_from(content.len()).map_err(|_| protocol_error("the name is too long"))?;
    let mut request = OPTION_MAGIC.to_vec();
    request.extend(option.to_be_bytes());
    request.extend(length.to_be_bytes());
    request.extend(content);
    stream.write_all(&request).await.map_err(connection_error)?;
    stream.flush().await.map_err(connection_error)?;
    let mut answers = Vec::new();
    loop {
        let magic = stream.read_u64().await.map_err(connection_error)?;
        let _option = stream.read_u32().await.map_err(connection_error)?;
        let kind = stream.read_u32().await.map_err(connection_error)?;
        let length = stream.read_u32().await.map_err(connection_error)?;
        if magic != OPTION_REPLY_MAGIC || length > MAX_REPLY_BYTES {
            return Err(protocol_error("the negotiation failed"));
        }
        let mut data = vec![0; length as usize];
        stream
            .read_exact(&mut data)
            .await
            .map_err(connection_error)?;
        match kind {
            REPLY_ACK => return Ok(answers),
            REPLY_ERROR.. => {
                let reason = String::from_utf8_lossy(&data);
                return Err(protocol_error(&format!("the disk is refused: {reason}")));
            }
            _ => answers.push((kind, data)),
        }
    }
}

/// A text the way the protocol wants it, after its length.
fn counted(text: &str) -> CoreResult<Vec<u8>> {
    let length = u32::try_from(text.len()).map_err(|_| protocol_error("the name is too long"))?;
    Ok([&length.to_be_bytes(), text.as_bytes()].concat())
}

/// Ends the negotiation. Returns the size and the flags of the disk.
async fn go(stream: &mut BoxedStream, export: &str) -> CoreResult<(u64, u16)> {
    let mut content = counted(export)?;
    // No additional information is asked for.
    content.extend(0u16.to_be_bytes());
    let answers = negotiate(stream, OPTION_GO, &content).await?;
    let infos = answers.iter().filter(|(kind, _)| *kind == REPLY_INFO);
    infos
        .filter_map(|(_, data)| parse_export(data))
        .next_back()
        .ok_or_else(|| protocol_error("the size is missing"))
}

fn request_header(kind: u16, handle: u64, offset: u64, length: u32) -> Vec<u8> {
    let mut header = REQUEST_MAGIC.to_be_bytes().to_vec();
    header.extend(0u16.to_be_bytes());
    header.extend(kind.to_be_bytes());
    header.extend(handle.to_be_bytes());
    header.extend(offset.to_be_bytes());
    header.extend(length.to_be_bytes());
    header
}

/// Asks which parts of a disk are marked in one of the dirty bitmaps that QEMU shows along with
/// it. Everything that is not in the answer has not changed.
pub async fn marked_ranges(
    mut stream: BoxedStream,
    export: &str,
    bitmap: &str,
) -> CoreResult<Vec<Range<u64>>> {
    let stream = &mut stream;
    greet(stream).await?;
    negotiate(stream, OPTION_STRUCTURED_REPLY, &[]).await?;
    let mut question = counted(export)?;
    question.extend(1u32.to_be_bytes());
    question.extend(counted(&format!("qemu:dirty-bitmap:{bitmap}"))?);
    let answers = negotiate(stream, OPTION_SET_META_CONTEXT, &question).await?;
    let mut contexts = answers.iter().filter(|(kind, _)| *kind == REPLY_CONTEXT);
    let context = contexts
        .next()
        .and_then(|(_, data)| be_u32(data, 0))
        .ok_or_else(|| protocol_error("it does not know what has changed"))?;
    let (size, _) = go(stream, export).await?;

    let mut ranges: Vec<Range<u64>> = Vec::new();
    let (mut offset, mut handle) = (0, 0);
    while offset < size {
        handle += 1;
        let length = (size - offset).min(STATUS_BYTES);
        let header = request_header(BLOCK_STATUS, handle, offset, length as u32);
        stream.write_all(&header).await.map_err(connection_error)?;
        stream.flush().await.map_err(connection_error)?;
        let before = offset;
        for (length, flags) in read_status(stream, handle, context).await? {
            // The last part may go beyond what was asked.
            let end = offset.saturating_add(u64::from(length)).min(size);
            if flags & STATUS_DIRTY != 0 {
                match ranges.last_mut() {
                    Some(last) if last.end == offset => last.end = end,
                    _ => ranges.push(offset..end),
                }
            }
            offset = end;
        }
        if offset == before {
            return Err(protocol_error("it does not say what has changed"));
        }
    }
    let header = request_header(DISCONNECT, handle + 1, 0, 0);
    stream.write_all(&header).await.map_err(connection_error)?;
    stream.shutdown().await.map_err(connection_error)?;
    Ok(ranges)
}

/// Lengths and flags of the parts that follow each other from the offset of the request.
async fn read_status(
    stream: &mut BoxedStream,
    handle: u64,
    context: u32,
) -> CoreResult<Vec<(u32, u32)>> {
    let mut parts = Vec::new();
    loop {
        let magic = stream.read_u32().await.map_err(connection_error)?;
        let flags = stream.read_u16().await.map_err(connection_error)?;
        let kind = stream.read_u16().await.map_err(connection_error)?;
        let answered = stream.read_u64().await.map_err(connection_error)?;
        let length = stream.read_u32().await.map_err(connection_error)?;
        if magic != CHUNK_MAGIC || answered != handle || length > MAX_STATUS_REPLY_BYTES {
            return Err(protocol_error("the answer belongs to something else"));
        }
        let mut data = vec![0; length as usize];
        stream
            .read_exact(&mut data)
            .await
            .map_err(connection_error)?;
        match kind {
            CHUNK_NONE => {}
            CHUNK_BLOCK_STATUS if be_u32(&data, 0) == Some(context) => {
                let words = data.get(4..).unwrap_or_default();
                for part in words.as_chunks::<8>().0 {
                    let part = be_u32(part, 0).zip(be_u32(part, 4));
                    parts.extend(part.filter(|(length, _)| *length > 0));
                }
            }
            _ => {
                let error = be_u32(&data, 0).unwrap_or_default();
                return Err(protocol_error(&format!("error {error}")));
            }
        }
        if flags & CHUNK_IS_LAST != 0 {
            return Ok(parts);
        }
    }
}

fn be_u32(data: &[u8], at: usize) -> Option<u32> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(bytes.try_into().ok()?))
}

fn parse_export(data: &[u8]) -> Option<(u64, u16)> {
    let kind = u16::from_be_bytes(data.get(..2)?.try_into().ok()?);
    let size = u64::from_be_bytes(data.get(2..10)?.try_into().ok()?);
    let flags = u16::from_be_bytes(data.get(10..12)?.try_into().ok()?);
    (kind == INFO_EXPORT).then_some((size, flags))
}

#[async_trait]
impl BlockAccess for NbdClient {
    fn size(&self) -> u64 {
        self.size
    }

    async fn read(&mut self, offset: u64, buffer: &mut [u8]) -> CoreResult<()> {
        self.request(READ, offset, buffer.len(), &[]).await?;
        self.stream
            .read_exact(buffer)
            .await
            .map(|_| ())
            .map_err(connection_error)
    }

    async fn write(&mut self, offset: u64, data: &[u8]) -> CoreResult<()> {
        self.ensure_writable()?;
        self.request(WRITE, offset, data.len(), data).await
    }

    async fn write_zeroes(&mut self, offset: u64, length: usize) -> CoreResult<()> {
        self.ensure_writable()?;
        if self.flags & FLAG_WRITE_ZEROES == 0 {
            return self.write(offset, &vec![0; length]).await;
        }
        self.request(WRITE_ZEROES, offset, length, &[]).await
    }

    async fn finish(&mut self) -> CoreResult<()> {
        if self.flags & FLAG_READ_ONLY == 0 {
            self.request(FLUSH, 0, 0, &[]).await?;
        }
        self.request(DISCONNECT, 0, 0, &[]).await?;
        self.stream.shutdown().await.map_err(connection_error)
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::DuplexStream;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// Serves `disk` once and returns what it contains at the end.
    async fn serve(mut stream: DuplexStream, mut disk: Vec<u8>) -> std::io::Result<Vec<u8>> {
        stream.write_all(GREETING).await?;
        stream.write_all(OPTION_MAGIC).await?;
        stream.write_u16(0b11).await?;
        let mut hello = [0; 4 + 8 + 4];
        stream.read_exact(&mut hello).await?;
        let length = stream.read_u32().await?;
        let mut option = vec![0; length as usize];
        stream.read_exact(&mut option).await?;
        let is_known = option.ends_with(b"disk0\0\0");
        let mut replies = vec![(REPLY_ACK, Vec::new())];
        if is_known {
            let mut info = INFO_EXPORT.to_be_bytes().to_vec();
            info.extend((disk.len() as u64).to_be_bytes());
            info.extend(FLAG_WRITE_ZEROES.to_be_bytes());
            replies.insert(0, (REPLY_INFO, info));
        } else {
            replies = vec![((1 << 31) + 6, b"no such disk".to_vec())];
        }
        for (kind, data) in replies {
            stream.write_u64(OPTION_REPLY_MAGIC).await?;
            stream.write_u32(OPTION_GO).await?;
            stream.write_u32(kind).await?;
            stream.write_u32(data.len() as u32).await?;
            stream.write_all(&data).await?;
        }
        if !is_known {
            return Ok(disk);
        }
        loop {
            let _magic = stream.read_u32().await?;
            let _flags = stream.read_u16().await?;
            let kind = stream.read_u16().await?;
            let handle = stream.read_u64().await?;
            let offset = stream.read_u64().await? as usize;
            let length = stream.read_u32().await? as usize;
            let range = offset..offset + length;
            let mut answer = Vec::new();
            match kind {
                READ => answer.extend_from_slice(&disk[range]),
                WRITE => {
                    stream.read_exact(&mut disk[range]).await?;
                }
                WRITE_ZEROES => disk[range].fill(0),
                DISCONNECT => break,
                _ => {}
            }
            stream.write_u32(REPLY_MAGIC).await?;
            stream.write_u32(0).await?;
            stream.write_u64(handle).await?;
            stream.write_all(&answer).await?;
        }
        Ok(disk)
    }

    async fn read_option(stream: &mut DuplexStream) -> std::io::Result<(u32, Vec<u8>)> {
        stream.read_u64().await?;
        let option = stream.read_u32().await?;
        let length = stream.read_u32().await?;
        let mut data = vec![0; length as usize];
        stream.read_exact(&mut data).await?;
        Ok((option, data))
    }

    /// Answers like QEMU for a disk of 3 GiB, of which every block of 1 GiB begins with 5 MiB
    /// that have changed.
    async fn serve_status(mut stream: DuplexStream) -> std::io::Result<Vec<u32>> {
        const SIZE: u64 = 3 << 30;
        stream.write_all(GREETING).await?;
        stream.write_all(OPTION_MAGIC).await?;
        stream.write_u16(0b11).await?;
        stream.read_u32().await?;
        let mut options = Vec::new();
        while options.last() != Some(&OPTION_GO) {
            let (option, data) = read_option(&mut stream).await?;
            options.push(option);
            let answer = match option {
                OPTION_SET_META_CONTEXT => {
                    assert!(data.ends_with(b"qemu:dirty-bitmap:changes"));
                    Some((
                        REPLY_CONTEXT,
                        [&9u32.to_be_bytes(), &b"changes"[..]].concat(),
                    ))
                }
                OPTION_GO => {
                    let mut info = INFO_EXPORT.to_be_bytes().to_vec();
                    info.extend(SIZE.to_be_bytes());
                    info.extend(FLAG_READ_ONLY.to_be_bytes());
                    Some((REPLY_INFO, info))
                }
                _ => None,
            };
            for (kind, data) in answer.into_iter().chain([(REPLY_ACK, Vec::new())]) {
                stream.write_u64(OPTION_REPLY_MAGIC).await?;
                stream.write_u32(option).await?;
                stream.write_u32(kind).await?;
                stream.write_u32(data.len() as u32).await?;
                stream.write_all(&data).await?;
            }
        }
        loop {
            stream.read_u32().await?;
            stream.read_u16().await?;
            let kind = stream.read_u16().await?;
            let handle = stream.read_u64().await?;
            let _offset = stream.read_u64().await?;
            let length = stream.read_u32().await?;
            if kind == DISCONNECT {
                return Ok(options);
            }
            assert_eq!((kind, length), (BLOCK_STATUS, 1 << 30));
            let changed = 5 << 20;
            let words = [9, changed, 1, length - changed, 0];
            for (flags, kind, data) in [
                (0, CHUNK_BLOCK_STATUS, words.map(u32::to_be_bytes).concat()),
                (CHUNK_IS_LAST, CHUNK_NONE, Vec::new()),
            ] {
                stream.write_u32(CHUNK_MAGIC).await?;
                stream.write_u16(flags).await?;
                stream.write_u16(kind).await?;
                stream.write_u64(handle).await?;
                stream.write_u32(data.len() as u32).await?;
                stream.write_all(&data).await?;
            }
        }
    }

    #[test]
    fn changed_parts_are_listed() -> TestResult {
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        runtime.block_on(async {
            let (near, far) = tokio::io::duplex(64);
            let server = tokio::spawn(serve_status(far));
            let ranges = marked_ranges(Box::pin(near), "disk0", "changes").await?;
            let changed = |at: u64| (at << 30)..(at << 30) + (5 << 20);
            assert_eq!(ranges, [changed(0), changed(1), changed(2)]);
            let options = [OPTION_STRUCTURED_REPLY, OPTION_SET_META_CONTEXT, OPTION_GO];
            assert_eq!(server.await??, options);
            Ok(())
        })
    }

    #[test]
    fn disks_are_read_and_filled() -> TestResult {
        let runtime = tokio::runtime::Builder::new_current_thread().build()?;
        runtime.block_on(async {
            let (near, far) = tokio::io::duplex(64);
            let server = tokio::spawn(serve(far, (0..=255).collect()));
            let mut disk = NbdClient::connect(Box::pin(near), "disk0").await?;
            assert_eq!(disk.size(), 256);
            let mut part = [0; 4];
            disk.read(100, &mut part).await?;
            assert_eq!(part, [100, 101, 102, 103]);
            disk.write(100, &[1, 2]).await?;
            disk.write_zeroes(102, 2).await?;
            disk.read(100, &mut part).await?;
            assert_eq!(part, [1, 2, 0, 0]);
            assert!(disk.read(254, &mut part).await.is_err());
            disk.finish().await?;
            let content = server.await??;
            assert_eq!(content[99..105], [99, 1, 2, 0, 0, 104]);

            let (near, far) = tokio::io::duplex(64);
            let server = tokio::spawn(serve(far, Vec::new()));
            let refused = NbdClient::connect(Box::pin(near), "disk1").await;
            let err = refused.err().ok_or("accepted")?.to_string();
            assert!(err.contains("no such disk"), "{err}");
            server.await??;
            Ok(())
        })
    }
}
