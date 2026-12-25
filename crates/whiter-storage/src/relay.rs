//! Local ends of the connections between two hosts, so that programs only see Unix sockets.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::UnixListener;
use tokio::task::{JoinHandle, JoinSet};
use whiter_core::{BoxedStream, CoreError, CoreResult, Progress, SharedLink};

use crate::process::{io_error, remove_file};

const BUFFER_BYTES: usize = 256 * 1024;

/// Socket whose connections all lead to one channel of the other host. Ends when dropped.
pub struct Relay {
    socket: PathBuf,
    task: JoinHandle<()>,
    failure: Arc<Mutex<Option<String>>>,
}

impl Relay {
    /// Starts to listen. What is sent to the other host counts as progress.
    pub fn start(
        socket: PathBuf,
        link: SharedLink,
        channel: &str,
        progress: Arc<Progress>,
    ) -> CoreResult<Self> {
        remove_file(&socket)?;
        let listener = UnixListener::bind(&socket).map_err(io_error("listen on", &socket))?;
        let failure = Arc::new(Mutex::new(None));
        let (channel, report) = (channel.to_owned(), Arc::clone(&failure));
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            while let Ok((local, _)) = listener.accept().await {
                let (link, channel) = (Arc::clone(&link), channel.clone());
                let (progress, report) = (Arc::clone(&progress), Arc::clone(&report));
                connections.spawn(async move {
                    let result = match link.connect(&channel).await {
                        Ok(remote) => pass_on(local, remote, &progress)
                            .await
                            .map_err(|err| format!("the connection broke off: {err}")),
                        Err(err) => Err(err.to_string()),
                    };
                    if let Err(message) = result {
                        let mut first = report.lock().unwrap_or_else(PoisonError::into_inner);
                        first.get_or_insert(message);
                    }
                });
            }
        });
        Ok(Self {
            socket,
            task,
            failure,
        })
    }

    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// Adds the cause to the error of a program, if the connection to the other host has
    /// failed.
    pub fn explain(&self, err: CoreError) -> CoreError {
        let failure = self.failure.lock().unwrap_or_else(PoisonError::into_inner);
        match failure.as_ref() {
            Some(cause) => {
                CoreError::Unavailable(format!("the other host cannot go on: {cause} ({err})"))
            }
            None => err,
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        self.task.abort();
        let _ = remove_file(&self.socket);
    }
}

async fn pass_on(
    local: tokio::net::UnixStream,
    remote: BoxedStream,
    progress: &Progress,
) -> io::Result<()> {
    let (local_reader, local_writer) = tokio::io::split(local);
    let (remote_reader, remote_writer) = tokio::io::split(remote);
    let out = copy(local_reader, remote_writer, |bytes| progress.advance(bytes));
    let back = copy(remote_reader, local_writer, |_| {});
    futures_util::future::try_join(out, back).await.map(|_| ())
}

async fn copy(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    note: impl Fn(u64),
) -> io::Result<()> {
    let mut buffer = vec![0; BUFFER_BYTES];
    loop {
        let length = from.read(&mut buffer).await?;
        let Some(data) = buffer.get(..length).filter(|data| !data.is_empty()) else {
            return to.shutdown().await;
        };
        to.write_all(data).await?;
        to.flush().await?;
        note(length as u64);
    }
}

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use tokio::net::UnixStream;
    use whiter_core::MigrationLink;

    use super::*;

    /// Answers everything with itself, like a mirror.
    struct Echo;

    #[async_trait]
    impl MigrationLink for Echo {
        async fn connect(&self, channel: &str) -> CoreResult<BoxedStream> {
            if channel != "echo" {
                return Err(CoreError::NotFound("no such channel".to_owned()));
            }
            let (near, far) = tokio::io::duplex(1024);
            tokio::spawn(async move {
                let (mut reader, mut writer) = tokio::io::split(far);
                let _ = tokio::io::copy(&mut reader, &mut writer).await;
                let _ = writer.shutdown().await;
            });
            Ok(Box::pin(near))
        }
    }

    #[test]
    fn data_goes_both_ways_and_failures_are_explained() -> Result<(), Box<dyn std::error::Error>> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let dir = tempfile::tempdir()?;
            let progress = Arc::new(Progress::default());
            let start = |name: &str, channel: &str| {
                let progress = Arc::clone(&progress);
                Relay::start(dir.path().join(name), Arc::new(Echo), channel, progress)
            };
            let relay = start("a", "echo")?;
            let mut stream = UnixStream::connect(relay.socket()).await?;
            let sent = vec![7; 100_000];
            let content = sent.clone();
            let (mut reader, mut writer) = stream.split();
            let write = async {
                writer.write_all(&content).await?;
                writer.shutdown().await
            };
            let mut received = Vec::new();
            let read = reader.read_to_end(&mut received);
            futures_util::future::try_join(write, read).await?;
            assert_eq!(received, sent);
            assert_eq!(progress.done(), 100_000);

            let broken = start("b", "other")?;
            let mut stream = UnixStream::connect(broken.socket()).await?;
            let mut rest = Vec::new();
            stream.read_to_end(&mut rest).await?;
            assert!(rest.is_empty());
            let err = broken.explain(CoreError::Hypervisor("Input/output error".to_owned()));
            assert!(err.to_string().contains("no such channel"), "{err}");
            Ok(())
        })
    }
}
