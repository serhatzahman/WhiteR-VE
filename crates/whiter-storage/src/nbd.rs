//! Client for the Network Block Device protocol, which QEMU and `qemu-nbd` serve disks with.
//!
//! Only what is needed to read or fill a disk from its first to its last byte: one request at a
//! time over an established connection.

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
const REPLY_ACK: u32 = 1;
const REPLY_INFO: u32 = 3;
const INFO_EXPORT: u16 = 0;
const MAX_REPLY_BYTES: u32 = 64 * 1024;

const FLAG_READ_ONLY: u16 = 1 << 1;
const FLAG_WRITE_ZEROES: u16 = 1 << 6;

const READ: u16 = 0;
const WRITE: u16 = 1;
const DISCONNECT: u16 = 2;
const FLUSH: u16 = 3;
const WRITE_ZEROES: u16 = 6;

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
        let name = export.as_bytes();
        let name_length =
            u32::try_from(name.len()).map_err(|_| protocol_error("the name is too long"))?;
        let mut request = CLIENT_FLAGS.to_be_bytes().to_vec();
        request.extend(OPTION_MAGIC);
        request.extend(OPTION_GO.to_be_bytes());
        request.extend((name_length + 6).to_be_bytes());
        request.extend(name_length.to_be_bytes());
        request.extend(name);
        // No additional information is asked for.
        request.extend(0u16.to_be_bytes());
        stream.write_all(&request).await.map_err(connection_error)?;
        stream.flush().await.map_err(connection_error)?;

        let mut export = None;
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
                REPLY_ACK => break,
                REPLY_INFO => export = parse_export(&data).or(export),
                _ => {
                    let reason = String::from_utf8_lossy(&data);
                    return Err(protocol_error(&format!("the disk is refused: {reason}")));
                }
            }
        }
        let (size, flags) = export.ok_or_else(|| protocol_error("the size is missing"))?;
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
        let mut header = REQUEST_MAGIC.to_be_bytes().to_vec();
        header.extend(0u16.to_be_bytes());
        header.extend(kind.to_be_bytes());
        header.extend(handle.to_be_bytes());
        header.extend(offset.to_be_bytes());
        // Below the limit checked above.
        header.extend((length as u32).to_be_bytes());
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
