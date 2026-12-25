//! Hardware or kernel timer that resets the host unless it hears from the daemon.

use std::fs::File;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tracing::error;
use whiter_core::{CoreError, CoreResult};

const FEED_INTERVAL: Duration = Duration::from_secs(1);
/// Tells the driver that the daemon ends on purpose.
const MAGIC_CLOSE: &[u8] = b"V";

nix::ioctl_readwrite!(
    /// `WDIOC_SETTIMEOUT`: the driver writes back what it has really set.
    set_timeout,
    b'W',
    6,
    nix::libc::c_int
);

struct State {
    /// No feeding after this, so the host is reset.
    healthy_until: Instant,
    /// Set for ending without a reset.
    disarm: bool,
}

/// An armed watchdog. The host is reset if [`Watchdog::confirm`] stays away for too long, also
/// because the daemon hangs or was killed. Dropping it disarms it.
pub struct Watchdog {
    state: Arc<Mutex<State>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Watchdog {
    pub fn arm(device: &Path, timeout: Duration, health: Duration) -> CoreResult<Self> {
        let failed = |err: &dyn std::fmt::Display| {
            CoreError::Hypervisor(format!("{} cannot be used: {err}", device.display()))
        };
        let mut file = File::options()
            .write(true)
            .open(device)
            .map_err(|err| failed(&err))?;
        let wanted = nix::libc::c_int::try_from(timeout.as_secs()).map_err(|err| failed(&err))?;
        let mut seconds = wanted;
        // SAFETY: the descriptor belongs to `file`, which outlives the call, and the kernel only
        // reads and writes the one integer that the pointer refers to.
        let set = unsafe { set_timeout(file.as_raw_fd(), &raw mut seconds) };
        if set.is_err() || seconds > wanted {
            let _ = file.write_all(MAGIC_CLOSE);
            return Err(failed(&format_args!(
                "it does not support a timeout of {wanted} seconds"
            )));
        }
        let state = Arc::new(Mutex::new(State {
            healthy_until: Instant::now() + health,
            disarm: false,
        }));
        let shared = Arc::clone(&state);
        // A thread of its own, so that a busy runtime does not count as a failure.
        let thread = std::thread::Builder::new()
            .name("watchdog".to_owned())
            .spawn(move || feed(file, &shared))
            .map_err(|err| failed(&err))?;
        Ok(Self {
            state,
            thread: Some(thread),
        })
    }

    /// Everything is fine for the next `health`.
    pub fn confirm(&self, health: Duration) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.healthy_until = Instant::now() + health;
    }
}

fn feed(mut device: File, state: &Mutex<State>) {
    let mut has_complained = false;
    loop {
        let (is_healthy, disarm) = {
            let state = state.lock().unwrap_or_else(PoisonError::into_inner);
            (state.healthy_until > Instant::now(), state.disarm)
        };
        if disarm {
            let _ = device.write_all(MAGIC_CLOSE);
            return;
        }
        if is_healthy {
            has_complained = false;
            // Without success the host is reset, which is what the watchdog is for.
            let _ = device.write_all(b"1");
        } else if !std::mem::replace(&mut has_complained, true) {
            error!("workloads could not be stopped in time, the watchdog will reset this host");
        }
        std::thread::sleep(FEED_INTERVAL);
    }
}

impl Drop for Watchdog {
    fn drop(&mut self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .disarm = true;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
