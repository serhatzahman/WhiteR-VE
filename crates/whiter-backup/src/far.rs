//! Repositories that are not on this host, but at the other end of a slow and unreliable line.
//!
//! [`FarFolder`] makes a [`Folder`] out of anything that can store, list, and delete files.

mod place;
mod s3;
mod sftp;

use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::{StreamExt, TryStreamExt, stream};
use rand::Rng;
use tokio::runtime::Handle;
use tokio::sync::oneshot;
use tracing::{debug, warn};
use uuid::Uuid;
use whiter_core::{CoreError, CoreResult};

pub use self::place::{FarAccess, FarPlace};
pub use self::sftp::host_key_of;
use crate::folder::{Folder, Found, Turn, join};

const PARALLEL: usize = 16;
const TRIES: u32 = 5;
const FIRST_PAUSE: Duration = Duration::from_millis(500);

/// What a place has to be able to do.
#[async_trait]
pub(crate) trait Far: Send + Sync + 'static {
    fn address(&self) -> String;

    async fn prepare(&self) -> CoreResult<()>;

    async fn names(&self, dir: &str) -> CoreResult<Vec<String>>;

    async fn tree(&self, dir: &str) -> CoreResult<Vec<Found>>;

    /// Everything, or only the first bytes. `None` if there is no such file.
    async fn read(&self, path: &str, first: Option<usize>) -> CoreResult<Option<Vec<u8>>>;

    async fn write(&self, path: &str, content: Vec<u8>) -> CoreResult<()>;

    /// Fine if there is no such file.
    async fn remove(&self, path: &str) -> CoreResult<()>;

    /// Removes the folders in `dir`, which do not have files any more.
    async fn remove_dir(&self, dir: &str) -> CoreResult<()>;

    async fn space(&self) -> Option<(u64, u64)>;
}

/// Why something did not work.
enum Trouble {
    /// It may work the next time.
    Passing(CoreError),
    Lasting(CoreError),
}

/// Between half and twice as long, so that hosts do not stay in step.
fn about(pause: Duration) -> Duration {
    pause.mul_f64(rand::thread_rng().gen_range(0.5..2.0))
}

/// Tries something that may be repeated until it works.
async fn persist<T, F>(mut act: impl FnMut() -> F) -> CoreResult<T>
where
    F: Future<Output = Result<T, Trouble>>,
{
    let mut pause = FIRST_PAUSE;
    let mut tries = 1;
    loop {
        match act().await {
            Ok(result) => return Ok(result),
            Err(Trouble::Passing(err)) if tries < TRIES => {
                debug!(error = %err, tries, "trying again");
                tokio::time::sleep(about(pause)).await;
                pause *= 2;
                tries += 1;
            }
            Err(Trouble::Passing(err) | Trouble::Lasting(err)) => return Err(err),
        }
    }
}

/// How hosts take turns.
#[derive(Clone, Copy)]
struct Pace {
    /// Whoever works says so this often.
    renew: Duration,
    /// Whoever has not said so for this long is gone.
    stale: Duration,
    retry: Duration,
}

const PACE: Pace = Pace {
    renew: Duration::from_secs(300),
    stale: Duration::from_secs(1200),
    retry: Duration::from_secs(2),
};

pub(crate) struct FarFolder<F> {
    far: Arc<F>,
    handle: Handle,
    pace: Pace,
}

fn is_over() -> CoreError {
    CoreError::Unavailable("the service is being stopped".to_owned())
}

/// Lets the runtime do something while this thread waits, which must not be one of its own.
fn wait_for<T: Send + 'static>(
    handle: &Handle,
    work: impl Future<Output = CoreResult<T>> + Send + 'static,
) -> CoreResult<T> {
    let (sender, receiver) = sync_channel(1);
    handle.spawn(async move {
        let _ = sender.send(work.await);
    });
    receiver.recv().map_err(|_| is_over())?
}

impl<F: Far> FarFolder<F> {
    /// Has to be called within a runtime.
    fn new(far: F) -> CoreResult<Self> {
        Ok(Self {
            far: Arc::new(far),
            handle: Handle::try_current().map_err(|_| is_over())?,
            pace: PACE,
        })
    }

    fn run<T, W>(&self, work: impl FnOnce(Arc<F>) -> W) -> CoreResult<T>
    where
        T: Send + 'static,
        W: Future<Output = CoreResult<T>> + Send + 'static,
    {
        wait_for(&self.handle, work(Arc::clone(&self.far)))
    }
}

impl<F: Far> Folder for FarFolder<F> {
    fn address(&self) -> String {
        self.far.address()
    }

    fn is_far(&self) -> bool {
        true
    }

    fn prepare(&self) -> CoreResult<()> {
        self.run(|far| async move { far.prepare().await })
    }

    fn names(&self, dir: &str) -> CoreResult<Vec<String>> {
        let dir = dir.to_owned();
        let mut names = self.run(|far| async move { far.names(&dir).await })?;
        names.sort_unstable();
        Ok(names)
    }

    fn tree(&self, dir: &str) -> CoreResult<Vec<Found>> {
        let dir = dir.to_owned();
        self.run(|far| async move { far.tree(&dir).await })
    }

    fn has(&self, path: &str) -> CoreResult<bool> {
        let path = path.to_owned();
        let start = self.run(|far| async move { far.read(&path, Some(1)).await })?;
        Ok(start.is_some())
    }

    fn read(&self, path: &str) -> CoreResult<Option<Vec<u8>>> {
        let path = path.to_owned();
        self.run(|far| async move { far.read(&path, None).await })
    }

    fn starts(&self, paths: &[String], length: usize) -> CoreResult<Vec<Vec<u8>>> {
        let paths = paths.to_vec();
        self.run(|far| async move {
            let read = |path: String| {
                let far = Arc::clone(&far);
                async move {
                    let start = far.read(&path, Some(length)).await?;
                    start.ok_or_else(|| CoreError::Storage(format!("{path} is missing")))
                }
            };
            let starts = stream::iter(paths).map(read).buffered(PARALLEL);
            starts.try_collect().await
        })
    }

    fn write(&self, path: &str, content: &[u8]) -> CoreResult<()> {
        let (path, content) = (path.to_owned(), content.to_vec());
        self.run(|far| async move { far.write(&path, content).await })
    }

    fn remove(&self, paths: &[String]) -> CoreResult<()> {
        let paths = paths.to_vec();
        self.run(|far| async move {
            let remove = |path: String| {
                let far = Arc::clone(&far);
                async move { far.remove(&path).await }
            };
            let removals = stream::iter(paths).map(remove).buffer_unordered(PARALLEL);
            removals.try_collect::<Vec<()>>().await.map(|_| ())
        })
    }

    fn remove_dir(&self, dir: &str) -> CoreResult<()> {
        let left = self.tree(dir)?;
        let left: Vec<String> = left.iter().map(|file| join(dir, &file.path)).collect();
        self.remove(&left)?;
        let dir = dir.to_owned();
        self.run(|far| async move { far.remove_dir(&dir).await })
    }

    fn lock(&self, dir: &str, patience: Duration) -> CoreResult<Box<dyn Turn>> {
        let dir = join(dir, "turns");
        let (pace, begin) = (self.pace, Instant::now());
        let path = self.run(|far| async move {
            loop {
                if let Some(path) = try_lock(far.as_ref(), &dir, pace).await? {
                    return Ok(path);
                }
                if begin.elapsed() > patience {
                    return Err(CoreError::Conflict(
                        "another host is working on the copies of this workload".to_owned(),
                    ));
                }
                tokio::time::sleep(about(pace.retry)).await;
            }
        })?;
        let renewed = Arc::new(Mutex::new(begin));
        let (stop, stopped) = oneshot::channel();
        let (done, is_done) = sync_channel(1);
        let far = Arc::clone(&self.far);
        let last = Arc::clone(&renewed);
        self.handle.spawn(async move {
            keep_turn(far.as_ref(), &path, pace, &last, stopped).await;
            let _ = done.send(());
        });
        Ok(Box::new(FarTurn {
            renewed,
            pace,
            stop: Some(stop),
            is_done: Mutex::new(is_done),
        }))
    }

    fn protect(&self, _path: &str) -> CoreResult<()> {
        Err(CoreError::Unsupported(
            "only a directory of a host can make files immutable".to_owned(),
        ))
    }

    fn ensure_space(&self) -> CoreResult<()> {
        Ok(())
    }

    fn space(&self) -> Option<(u64, u64)> {
        self.run(|far| async move { Ok(far.space().await) }).ok()?
    }
}

/// Announces the wish, and has the turn if nobody else has announced theirs. Because everyone
/// writes before looking, two can never both believe to be alone.
async fn try_lock(far: &impl Far, dir: &str, pace: Pace) -> CoreResult<Option<String>> {
    let own = Uuid::new_v4().to_string();
    let path = join(dir, &own);
    far.write(&path, b"working".to_vec()).await?;
    let all = far.tree(dir).await?;
    // Only the clock of the place is compared with itself.
    let now = all.iter().find(|file| file.path == own);
    let now = now
        .map(|file| file.modified)
        .ok_or_else(|| CoreError::Storage(format!("{} does not show new files", far.address())))?;
    let stale = i64::try_from(pace.stale.as_millis()).unwrap_or(i64::MAX);
    let mut is_alone = true;
    for other in all.iter().filter(|file| file.path != own) {
        if now - other.modified > stale {
            warn!(
                place = far.address(),
                "a host has disappeared during its work on copies"
            );
            far.remove(&join(dir, &other.path)).await?;
        } else {
            is_alone = false;
        }
    }
    if is_alone {
        return Ok(Some(path));
    }
    far.remove(&path).await?;
    Ok(None)
}

async fn keep_turn(
    far: &impl Far,
    path: &str,
    pace: Pace,
    renewed: &Mutex<Instant>,
    mut stopped: oneshot::Receiver<()>,
) {
    // The end interrupts the pause only, so that nothing is written after the removal.
    while tokio::time::timeout(pace.renew, &mut stopped)
        .await
        .is_err()
    {
        let begin = Instant::now();
        match far.write(path, b"working".to_vec()).await {
            Ok(()) => *renewed.lock().unwrap_or_else(PoisonError::into_inner) = begin,
            Err(err) => warn!(error = %err, "failed to renew the turn at a far place"),
        }
    }
    if let Err(err) = far.remove(path).await {
        warn!(error = %err, "failed to end the turn at a far place");
    }
}

struct FarTurn {
    renewed: Arc<Mutex<Instant>>,
    pace: Pace,
    stop: Option<oneshot::Sender<()>>,
    is_done: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl Turn for FarTurn {
    fn check(&self) -> CoreResult<()> {
        let renewed = *self.renewed.lock().unwrap_or_else(PoisonError::into_inner);
        if renewed.elapsed() * 4 < self.pace.stale * 3 {
            return Ok(());
        }
        Err(CoreError::Unavailable(
            "the connection was interrupted for so long that another host may have begun to work \
             on the same copies"
                .to_owned(),
        ))
    }
}

impl Drop for FarTurn {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        let is_done = self.is_done.lock().unwrap_or_else(PoisonError::into_inner);
        if is_done.recv_timeout(Duration::from_secs(60)) == Err(RecvTimeoutError::Timeout) {
            debug!("the end of a turn at a far place takes long");
        }
    }
}

#[cfg(test)]
mod tests;
