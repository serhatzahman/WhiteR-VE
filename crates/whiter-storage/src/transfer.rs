//! Copying volumes between hosts.
//!
//! The receiving host exports an incomplete volume with `qemu-nbd` on a Unix socket, and the
//! sending host lets `qemu-img` write to it through a [`Relay`]. Both ends read and write what
//! the guest sees, so the two pools can be of different kinds, and an encrypted volume is
//! encrypted again on arrival.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;
use tokio::net::UnixStream;
use whiter_core::json::object;
use whiter_core::{BoxedDisk, CoreError, CoreResult};

use crate::nbd::NbdClient;
use crate::path_text;
use crate::pool::{Pool, VolumeState};
use crate::process::{create_private_dir, find_process, io_error, remove_file, run, terminate};
use crate::relay::Relay;
use crate::volume::{KEY_SECRET, image_options};

/// Writing out what is still in memory can take a while.
const END_TIMEOUT: Duration = Duration::from_secs(60);

/// Program that serves one volume on a socket. It ends by itself with its first connection.
struct Server {
    socket: PathBuf,
    pid_file: PathBuf,
}

impl Server {
    fn new(dir: &Path, disk: &str, kind: &str) -> Self {
        Self {
            socket: dir.join(format!("{disk}.{kind}")),
            pid_file: dir.join(format!("{disk}.{kind}-pid")),
        }
    }

    fn argument(&self) -> CoreResult<String> {
        Ok(format!("--socket={}", path_text(&self.socket)?))
    }

    /// Starts the server and connects to it.
    async fn open(
        &self,
        qemu_nbd: &Path,
        options: &[&str],
        node: &Value,
        key: Option<&str>,
    ) -> CoreResult<UnixStream> {
        self.end().await?;
        if let Some(dir) = self.socket.parent() {
            create_private_dir(dir)?;
        }
        let image = image_options(node);
        let socket = self.argument()?;
        let pid_file = format!("--pid-file={}", path_text(&self.pid_file)?);
        let secret = format!("secret,id={KEY_SECRET},file=/dev/stdin");
        let mut args = vec![socket.as_str(), &pid_file, "--fork"];
        args.extend(options);
        if key.is_some() {
            args.extend(["--object", &secret]);
        }
        args.extend(["--image-opts", &image]);
        run(qemu_nbd, &args, key).await?;
        UnixStream::connect(&self.socket)
            .await
            .map_err(io_error("connect to", &self.socket))
    }

    /// Waits until it has ended by itself.
    async fn finish(&self) -> CoreResult<()> {
        let argument = self.argument()?;
        let deadline = tokio::time::Instant::now() + END_TIMEOUT;
        while find_process(&self.pid_file, &argument).is_some() {
            if tokio::time::Instant::now() > deadline {
                return Err(CoreError::Hypervisor(
                    "the server of a disk does not end".to_owned(),
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        self.end().await
    }

    async fn end(&self) -> CoreResult<()> {
        terminate(&self.pid_file, &self.argument()?, END_TIMEOUT).await?;
        remove_file(&self.pid_file)?;
        remove_file(&self.socket)
    }
}

/// Server that fills one volume from outside.
pub struct Receiver(Server);

impl Receiver {
    /// `dir` belongs to the workload, and `disk` is unique in it.
    pub fn new(dir: &Path, disk: &str) -> Self {
        Self(Server::new(dir, disk, "nbd"))
    }

    /// Starts the server for an incomplete volume and connects to it.
    pub async fn open(
        &self,
        qemu_nbd: &Path,
        pool: &Pool,
        volume: &str,
        size_gib: u32,
        key: Option<&str>,
    ) -> CoreResult<UnixStream> {
        if pool.state(volume).await? != VolumeState::Incomplete {
            return Err(CoreError::Conflict(format!(
                "volume {volume} does not wait for content"
            )));
        }
        let node = pool
            .volume(volume)
            .blockdev("in", size_gib, key.is_some())?;
        self.0
            .open(qemu_nbd, &["--discard=unmap"], &node, key)
            .await
    }

    /// Waits until everything that has arrived is stored.
    pub async fn finish(&self) -> CoreResult<()> {
        self.0.finish().await
    }

    /// Stops the server if there is one.
    pub async fn end(&self) -> CoreResult<()> {
        self.0.end().await
    }
}

/// Server that shows the content of a volume nobody is writing to.
pub struct Exporter {
    server: Server,
    disk: String,
}

impl Exporter {
    /// `dir` belongs to the workload, and `disk` is unique in it.
    pub fn new(dir: &Path, disk: &str) -> Self {
        Self {
            server: Server::new(dir, disk, "export"),
            disk: disk.to_owned(),
        }
    }

    pub async fn open(
        &self,
        qemu_nbd: &Path,
        pool: &Pool,
        volume: &str,
        size_gib: u32,
        key: Option<&str>,
    ) -> CoreResult<BoxedDisk> {
        if pool.state(volume).await? != VolumeState::Complete {
            return Err(CoreError::Conflict(format!(
                "volume {volume} is not complete"
            )));
        }
        let node = pool
            .volume(volume)
            .blockdev("out", size_gib, key.is_some())?;
        let name = format!("--export-name={}", self.disk);
        let options = ["--read-only", name.as_str()];
        let stream = self.server.open(qemu_nbd, &options, &node, key).await?;
        let client = NbdClient::connect(Box::pin(stream), &self.disk).await?;
        Ok(Box::new(client))
    }

    /// Stops the server if there is one.
    pub async fn end(&self) -> CoreResult<()> {
        self.server.end().await
    }
}

impl Pool {
    /// Sends the content of a volume that nobody is writing to.
    pub async fn send(
        &self,
        name: &str,
        size_gib: u32,
        key: Option<&str>,
        relay: &Relay,
    ) -> CoreResult<()> {
        let source = self.volume(name).blockdev("out", size_gib, key.is_some())?;
        let source = image_options(&source);
        let target = image_options(&nbd_node(relay.socket())?);
        let secret = format!("secret,id={KEY_SECRET},file=/dev/stdin");
        let mut args = vec!["convert", "-n", "--image-opts", "--target-image-opts"];
        if key.is_some() {
            args.extend(["--object", &secret]);
        } else {
            // New volumes read as zeros unless they are encrypted.
            args.push("--target-is-zero");
        }
        args.extend([source.as_str(), &target]);
        let sent = run(self.qemu_img(), &args, key).await;
        sent.map(|_| ()).map_err(|err| relay.explain(err))
    }
}

fn nbd_node(socket: &Path) -> CoreResult<Value> {
    let server = object([
        ("type", Value::from("unix")),
        ("path", Value::from(path_text(socket)?)),
    ]);
    Ok(object([
        ("driver", Value::from("raw")),
        (
            "file",
            object([("driver", Value::from("nbd")), ("server", server)]),
        ),
    ]))
}
