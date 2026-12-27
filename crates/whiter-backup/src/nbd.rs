//! Serves stored disks with the Network Block Device protocol, so that QEMU can use them without
//! waiting for them to be restored.
//!
//! The server is read-only. It tells which parts are empty, because a copy made of what it serves
//! should not take more space than the original.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, PoisonError, RwLock};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Semaphore, mpsc};
use tracing::warn;

use crate::reader::StoredDisk;

const OPTION_MAGIC: u64 = 0x4948_4156_454f_5054;
const OPTION_REPLY_MAGIC: u64 = 0x0003_e889_0455_65a9;
const REQUEST_MAGIC: u32 = 0x2560_9513;
const SIMPLE_REPLY_MAGIC: u32 = 0x6744_6698;
const CHUNK_REPLY_MAGIC: u32 = 0x668e_33ef;

/// Fixed newstyle negotiation, and no padding if the client agrees.
const HANDSHAKE_FLAGS: u16 = 0b11;
const NO_PADDING: u32 = 0b10;

const OPTION_EXPORT_NAME: u32 = 1;
const OPTION_ABORT: u32 = 2;
const OPTION_INFO: u32 = 6;
const OPTION_GO: u32 = 7;
const OPTION_STRUCTURED_REPLY: u32 = 8;
const OPTION_SET_META_CONTEXT: u32 = 10;

const REPLY_ACK: u32 = 1;
const REPLY_INFO: u32 = 3;
const REPLY_META_CONTEXT: u32 = 4;
const REPLY_UNSUPPORTED: u32 = (1 << 31) + 1;
const REPLY_INVALID: u32 = (1 << 31) + 3;
const REPLY_UNKNOWN: u32 = (1 << 31) + 6;

const INFO_EXPORT: u16 = 0;
const INFO_BLOCK_SIZE: u16 = 3;
/// The only one that every client knows.
const CONTEXT: &[u8] = b"base:allocation";
const CONTEXT_ID: u32 = 1;

/// Has flags, is read-only, and shows the same on every connection.
const EXPORT_FLAGS: u16 = 1 | (1 << 1) | (1 << 8);

const READ: u16 = 0;
const WRITE: u16 = 1;
const DISCONNECT: u16 = 2;
const FLUSH: u16 = 3;
const BLOCK_STATUS: u16 = 7;
const FLAG_ONE_EXTENT: u16 = 1 << 3;

const CHUNK_DONE: u16 = 1;
const CHUNK_DATA: u16 = 1;
const CHUNK_BLOCK_STATUS: u16 = 5;
const CHUNK_ERROR: u16 = (1 << 15) + 1;
/// Reads as zeros and takes no space.
const STATUS_EMPTY: u32 = 0b11;

const NOT_PERMITTED: u32 = 1;
const IO_ERROR: u32 = 5;
const INVALID: u32 = 22;

const MAX_OPTION_BYTES: u32 = 64 * 1024;
const MAX_REQUEST_BYTES: u32 = 32 * 1024 * 1024;
const PREFERRED_BYTES: u32 = 64 * 1024;
/// Requests of one connection that are worked on at a time.
const PARALLEL: usize = 16;
const MAX_EXTENTS: usize = 4096;

/// Disks by the name they are served under.
#[derive(Clone, Default)]
pub struct Exports(Arc<RwLock<HashMap<String, Arc<StoredDisk>>>>);

impl Exports {
    pub fn insert(&self, name: String, disk: Arc<StoredDisk>) {
        let mut exports = self.0.write().unwrap_or_else(PoisonError::into_inner);
        exports.insert(name, disk);
    }

    /// Those who are connected already can go on.
    pub fn remove(&self, name: &str) {
        let mut exports = self.0.write().unwrap_or_else(PoisonError::into_inner);
        exports.remove(name);
    }

    fn get(&self, name: &str) -> Option<Arc<StoredDisk>> {
        let exports = self.0.read().unwrap_or_else(PoisonError::into_inner);
        exports.get(name).cloned()
    }
}

struct Negotiated {
    disk: Arc<StoredDisk>,
    structured: bool,
    has_context: bool,
}

fn strange(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_owned())
}

/// Takes `length` bytes off the front of `data`.
fn take<'a>(data: &mut &'a [u8], length: usize) -> io::Result<&'a [u8]> {
    let (taken, rest) = data
        .split_at_checked(length)
        .ok_or_else(|| strange("an option is too short"))?;
    *data = rest;
    Ok(taken)
}

fn take_u32(data: &mut &[u8]) -> io::Result<u32> {
    let bytes = take(data, 4)?.try_into();
    bytes
        .map(u32::from_be_bytes)
        .map_err(|_| strange("an option is too short"))
}

fn take_text<'a>(data: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let length = take_u32(data)?;
    take(data, usize::try_from(length).unwrap_or(usize::MAX))
}

/// Talks to one client until it leaves.
pub async fn serve(
    stream: impl AsyncRead + AsyncWrite + Send + Unpin + 'static,
    exports: &Exports,
) -> io::Result<()> {
    let (mut reader, mut writer) = tokio::io::split(stream);
    let Some(negotiated) = negotiate(&mut reader, &mut writer, exports).await? else {
        return Ok(());
    };
    let (replies, mut to_send) = mpsc::channel::<Vec<u8>>(PARALLEL);
    let send = async move {
        while let Some(reply) = to_send.recv().await {
            writer.write_all(&reply).await?;
            writer.flush().await?;
        }
        Ok(())
    };
    // The channel ends with the last request, so everything is answered before the end.
    let receive = receive(&mut reader, Arc::new(negotiated), replies);
    futures_util::future::try_join(receive, send)
        .await
        .map(|_| ())
}

async fn reply(
    writer: &mut (impl AsyncWrite + Unpin),
    option: u32,
    kind: u32,
    data: &[u8],
) -> io::Result<()> {
    let mut message = OPTION_REPLY_MAGIC.to_be_bytes().to_vec();
    message.extend(option.to_be_bytes());
    message.extend(kind.to_be_bytes());
    // Replies are always short.
    message.extend((data.len() as u32).to_be_bytes());
    message.extend(data);
    writer.write_all(&message).await?;
    writer.flush().await
}

async fn negotiate(
    reader: &mut (impl AsyncRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    exports: &Exports,
) -> io::Result<Option<Negotiated>> {
    let greeting = [
        &b"NBDMAGIC"[..],
        &OPTION_MAGIC.to_be_bytes(),
        &HANDSHAKE_FLAGS.to_be_bytes(),
    ];
    writer.write_all(&greeting.concat()).await?;
    writer.flush().await?;
    let client_flags = reader.read_u32().await?;
    let mut structured = false;
    let mut context_of = None;
    loop {
        if reader.read_u64().await? != OPTION_MAGIC {
            return Err(strange("the client does not speak the protocol"));
        }
        let option = reader.read_u32().await?;
        let length = reader.read_u32().await?;
        if length > MAX_OPTION_BYTES {
            return Err(strange("an option is too long"));
        }
        let mut data = vec![0; length as usize];
        reader.read_exact(&mut data).await?;
        let mut data = data.as_slice();
        match option {
            OPTION_EXPORT_NAME => {
                // There is no way to refuse except for hanging up.
                let name = String::from_utf8_lossy(data).into_owned();
                let disk = exports
                    .get(&name)
                    .ok_or_else(|| strange("the client wants an unknown disk"))?;
                let mut answer = disk.size().to_be_bytes().to_vec();
                answer.extend(EXPORT_FLAGS.to_be_bytes());
                if client_flags & NO_PADDING == 0 {
                    answer.extend([0; 124]);
                }
                writer.write_all(&answer).await?;
                writer.flush().await?;
                return Ok(Some(Negotiated {
                    disk,
                    structured,
                    has_context: context_of == Some(name),
                }));
            }
            OPTION_ABORT => {
                reply(writer, option, REPLY_ACK, &[]).await?;
                return Ok(None);
            }
            OPTION_INFO | OPTION_GO => {
                let name = take_text(&mut data)?;
                let name = String::from_utf8_lossy(name).into_owned();
                let Some(disk) = exports.get(&name) else {
                    reply(writer, option, REPLY_UNKNOWN, b"no such disk").await?;
                    continue;
                };
                let mut info = INFO_EXPORT.to_be_bytes().to_vec();
                info.extend(disk.size().to_be_bytes());
                info.extend(EXPORT_FLAGS.to_be_bytes());
                reply(writer, option, REPLY_INFO, &info).await?;
                let mut sizes = INFO_BLOCK_SIZE.to_be_bytes().to_vec();
                for size in [1, PREFERRED_BYTES, MAX_REQUEST_BYTES] {
                    sizes.extend(size.to_be_bytes());
                }
                reply(writer, option, REPLY_INFO, &sizes).await?;
                reply(writer, option, REPLY_ACK, &[]).await?;
                if option == OPTION_GO {
                    return Ok(Some(Negotiated {
                        disk,
                        structured,
                        has_context: context_of == Some(name),
                    }));
                }
            }
            OPTION_STRUCTURED_REPLY => {
                structured = data.is_empty();
                let answer = if structured { REPLY_ACK } else { REPLY_INVALID };
                reply(writer, option, answer, &[]).await?;
            }
            OPTION_SET_META_CONTEXT if structured => {
                let name = String::from_utf8_lossy(take_text(&mut data)?).into_owned();
                let mut is_wanted = false;
                for _ in 0..take_u32(&mut data)? {
                    is_wanted |= take_text(&mut data)? == CONTEXT;
                }
                context_of = is_wanted.then_some(name);
                if is_wanted {
                    let context = [&CONTEXT_ID.to_be_bytes()[..], CONTEXT].concat();
                    reply(writer, option, REPLY_META_CONTEXT, &context).await?;
                }
                reply(writer, option, REPLY_ACK, &[]).await?;
            }
            _ => reply(writer, option, REPLY_UNSUPPORTED, &[]).await?,
        }
    }
}

#[derive(Clone, Copy)]
struct Request {
    flags: u16,
    kind: u16,
    handle: u64,
    offset: u64,
    length: u32,
}

async fn receive(
    reader: &mut (impl AsyncRead + Unpin),
    negotiated: Arc<Negotiated>,
    replies: mpsc::Sender<Vec<u8>>,
) -> io::Result<()> {
    let permits = Arc::new(Semaphore::new(PARALLEL));
    loop {
        let magic = match reader.read_u32().await {
            // It has left without saying goodbye.
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(()),
            magic => magic?,
        };
        if magic != REQUEST_MAGIC {
            return Err(strange("a request is damaged"));
        }
        let request = Request {
            flags: reader.read_u16().await?,
            kind: reader.read_u16().await?,
            handle: reader.read_u64().await?,
            offset: reader.read_u64().await?,
            length: reader.read_u32().await?,
        };
        if request.kind == DISCONNECT {
            return Ok(());
        }
        if request.kind == WRITE {
            let mut content = (&mut *reader).take(request.length.into());
            tokio::io::copy(&mut content, &mut tokio::io::sink()).await?;
        }
        let permit = Arc::clone(&permits)
            .acquire_owned()
            .await
            .map_err(io::Error::other)?;
        let (negotiated, replies) = (Arc::clone(&negotiated), replies.clone());
        tokio::spawn(async move {
            let answer = tokio::task::spawn_blocking(move || negotiated.answer(request)).await;
            if let Ok(answer) = answer {
                let _ = replies.send(answer).await;
            }
            drop(permit);
        });
    }
}

impl Negotiated {
    fn answer(&self, request: Request) -> Vec<u8> {
        let end = request.offset.checked_add(request.length.into());
        let is_inside = end.is_some_and(|end| end <= self.disk.size());
        match request.kind {
            READ if is_inside && request.length <= MAX_REQUEST_BYTES => self.read(request),
            BLOCK_STATUS if is_inside && request.length > 0 && self.has_context => {
                self.block_status(request)
            }
            FLUSH => self.end(request, 0),
            READ | BLOCK_STATUS => self.end(request, INVALID),
            _ => self.end(request, NOT_PERMITTED),
        }
    }

    /// The beginning of a structured reply that consists of one chunk.
    fn chunk(request: Request, kind: u16, length: usize) -> Vec<u8> {
        let mut answer = Vec::with_capacity(20 + length);
        answer.extend(CHUNK_REPLY_MAGIC.to_be_bytes());
        answer.extend(CHUNK_DONE.to_be_bytes());
        answer.extend(kind.to_be_bytes());
        answer.extend(request.handle.to_be_bytes());
        // Little more than what was asked for.
        answer.extend((length as u32).to_be_bytes());
        answer
    }

    fn simple(request: Request, error: u32) -> Vec<u8> {
        let mut answer = SIMPLE_REPLY_MAGIC.to_be_bytes().to_vec();
        answer.extend(error.to_be_bytes());
        answer.extend(request.handle.to_be_bytes());
        answer
    }

    /// Answers without content.
    fn end(&self, request: Request, error: u32) -> Vec<u8> {
        if !self.structured || error == 0 {
            return Self::simple(request, error);
        }
        let mut answer = Self::chunk(request, CHUNK_ERROR, 6);
        answer.extend(error.to_be_bytes());
        answer.extend(0u16.to_be_bytes());
        answer
    }

    fn read(&self, request: Request) -> Vec<u8> {
        let length = request.length as usize;
        let mut answer = if self.structured {
            let mut answer = Self::chunk(request, CHUNK_DATA, length + 8);
            answer.extend(request.offset.to_be_bytes());
            answer
        } else {
            Self::simple(request, 0)
        };
        let start = answer.len();
        answer.resize(start + length, 0);
        let content = answer.get_mut(start..).unwrap_or_default();
        match self.disk.read_at(request.offset, content) {
            Ok(()) => answer,
            Err(err) => {
                warn!(error = %err, "failed to read from a stored disk");
                self.end(request, IO_ERROR)
            }
        }
    }

    fn block_status(&self, request: Request) -> Vec<u8> {
        let mut extents = self.disk.extents(request.offset, request.length.into());
        let limit = if request.flags & FLAG_ONE_EXTENT == 0 {
            MAX_EXTENTS
        } else {
            1
        };
        extents.truncate(limit);
        let mut answer = Self::chunk(request, CHUNK_BLOCK_STATUS, 4 + 8 * extents.len());
        answer.extend(CONTEXT_ID.to_be_bytes());
        for extent in extents {
            // Not longer than the request.
            answer.extend((extent.length as u32).to_be_bytes());
            let status = if extent.is_empty { STATUS_EMPTY } else { 0 };
            answer.extend(status.to_be_bytes());
        }
        answer
    }
}

/// Listens on a socket until it is dropped.
#[cfg(unix)]
pub struct Server {
    task: tokio::task::JoinHandle<()>,
    socket: std::path::PathBuf,
}

#[cfg(unix)]
impl Server {
    /// Only users of the directory of the socket can connect.
    pub fn start(socket: &std::path::Path, exports: Exports) -> whiter_core::CoreResult<Self> {
        match std::fs::remove_file(socket) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            result => result.map_err(crate::folder::failed("remove", socket))?,
        }
        let listener = tokio::net::UnixListener::bind(socket)
            .map_err(crate::folder::failed("listen on", socket))?;
        let task = tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let exports = exports.clone();
                        tokio::spawn(async move {
                            if let Err(err) = serve(stream, &exports).await {
                                warn!(error = %err, "the connection of a stored disk broke off");
                            }
                        });
                    }
                    Err(err) => {
                        warn!(error = %err, "failed to accept a connection");
                        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                    }
                }
            }
        });
        Ok(Self {
            task,
            socket: socket.to_owned(),
        })
    }
}

#[cfg(unix)]
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
        let _ = std::fs::remove_file(&self.socket);
    }
}

#[cfg(test)]
mod tests {
    use tokio::io::DuplexStream;

    use super::*;
    use crate::chunk::CHUNK_BYTES;
    use crate::reader::tests::stored;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn run<T>(
        test: impl Future<Output = Result<T, Box<dyn std::error::Error>>>,
    ) -> Result<T, Box<dyn std::error::Error>> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(test)
    }

    async fn option(client: &mut DuplexStream, kind: u32, data: &[u8]) -> io::Result<()> {
        client.write_u64(OPTION_MAGIC).await?;
        client.write_u32(kind).await?;
        client.write_u32(data.len() as u32).await?;
        client.write_all(data).await
    }

    async fn answer(client: &mut DuplexStream) -> io::Result<(u32, Vec<u8>)> {
        assert_eq!(client.read_u64().await?, OPTION_REPLY_MAGIC);
        client.read_u32().await?;
        let kind = client.read_u32().await?;
        let mut data = vec![0; client.read_u32().await? as usize];
        client.read_exact(&mut data).await?;
        Ok((kind, data))
    }

    async fn ask(client: &mut DuplexStream, request: Request) -> io::Result<()> {
        client.write_u32(REQUEST_MAGIC).await?;
        client.write_u16(request.flags).await?;
        client.write_u16(request.kind).await?;
        client.write_u64(request.handle).await?;
        client.write_u64(request.offset).await?;
        client.write_u32(request.length).await
    }

    /// Kind and content of a chunk that is the whole answer.
    async fn chunk(client: &mut DuplexStream, handle: u64) -> io::Result<(u16, Vec<u8>)> {
        assert_eq!(client.read_u32().await?, CHUNK_REPLY_MAGIC);
        assert_eq!(client.read_u16().await?, CHUNK_DONE);
        let kind = client.read_u16().await?;
        assert_eq!(client.read_u64().await?, handle);
        let mut data = vec![0; client.read_u32().await? as usize];
        client.read_exact(&mut data).await?;
        Ok((kind, data))
    }

    fn named(name: &str, rest: &[u8]) -> Vec<u8> {
        let length = (name.len() as u32).to_be_bytes();
        [&length[..], name.as_bytes(), rest].concat()
    }

    #[test]
    fn disks_are_served_with_their_gaps() -> TestResult {
        run(async {
            let dir = tempfile::tempdir()?;
            let step = CHUNK_BYTES;
            let mut content = vec![0; 2 * step];
            content[step + 1..step + 4].copy_from_slice(b"abc");
            let exports = Exports::default();
            exports.insert("vm/disk0".to_owned(), stored(dir.path(), &content)?);
            let (mut client, server) = tokio::io::duplex(1 << 20);
            let served = tokio::spawn(async move { serve(server, &exports).await });

            let mut greeting = [0; 18];
            client.read_exact(&mut greeting).await?;
            assert_eq!(&greeting[..8], b"NBDMAGIC");
            client.write_u32(3).await?;
            // Something this server does not know.
            option(&mut client, 99, b"").await?;
            assert_eq!(answer(&mut client).await?.0, REPLY_UNSUPPORTED);
            option(&mut client, OPTION_STRUCTURED_REPLY, b"").await?;
            assert_eq!(answer(&mut client).await?.0, REPLY_ACK);
            let query = [&1u32.to_be_bytes()[..], &named("base:allocation", b"")].concat();
            option(
                &mut client,
                OPTION_SET_META_CONTEXT,
                &named("vm/disk0", &query),
            )
            .await?;
            assert_eq!(answer(&mut client).await?.0, REPLY_META_CONTEXT);
            assert_eq!(answer(&mut client).await?.0, REPLY_ACK);
            option(&mut client, OPTION_GO, &named("other", &[0, 0])).await?;
            assert_eq!(answer(&mut client).await?.0, REPLY_UNKNOWN);
            option(&mut client, OPTION_GO, &named("vm/disk0", &[0, 0])).await?;
            let (kind, info) = answer(&mut client).await?;
            assert_eq!(kind, REPLY_INFO);
            assert_eq!(info[2..10], (2 * step as u64).to_be_bytes());
            assert_eq!(answer(&mut client).await?.0, REPLY_INFO);
            assert_eq!(answer(&mut client).await?.0, REPLY_ACK);

            let request = Request {
                flags: 0,
                kind: READ,
                handle: 1,
                offset: step as u64 - 1,
                length: 6,
            };
            ask(&mut client, request).await?;
            let (kind, data) = chunk(&mut client, 1).await?;
            assert_eq!((kind, &data[8..]), (CHUNK_DATA, &b"\0\0abc\0"[..]));
            let everything = Request {
                kind: BLOCK_STATUS,
                offset: 0,
                length: 2 * step as u32,
                ..request
            };
            ask(&mut client, everything).await?;
            let (kind, data) = chunk(&mut client, 1).await?;
            let part = (step as u32).to_be_bytes();
            let expected = [
                &CONTEXT_ID.to_be_bytes()[..],
                &part,
                &STATUS_EMPTY.to_be_bytes(),
                &part,
                &[0; 4],
            ];
            assert_eq!((kind, data), (CHUNK_BLOCK_STATUS, expected.concat()));

            let write = Request {
                kind: WRITE,
                length: 3,
                ..request
            };
            ask(&mut client, write).await?;
            client.write_all(b"new").await?;
            let (kind, data) = chunk(&mut client, 1).await?;
            assert_eq!(
                (kind, &data[..4]),
                (CHUNK_ERROR, &NOT_PERMITTED.to_be_bytes()[..])
            );
            let beyond = Request {
                offset: 2 * step as u64 - 1,
                ..request
            };
            ask(&mut client, beyond).await?;
            assert_eq!(chunk(&mut client, 1).await?.0, CHUNK_ERROR);
            let bye = Request {
                kind: DISCONNECT,
                ..request
            };
            ask(&mut client, bye).await?;
            served.await??;
            Ok(())
        })
    }
}
